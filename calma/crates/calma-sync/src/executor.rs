//! End-to-end sync run orchestrator (`FR-11`, `FR-12`, `FR-13`, `EC-6`, `EC-14`, `NFR-3`).

use std::sync::Arc;

use calma_connector::{decrypt_secret, refresh_catalog, sanitize_error_with_secret};
use calma_core::{HostAllowlist, SecretCipher, SecretString};
use calma_store::{
    ConnectorRecord, ConnectorRepo, SyncErrorClass, SyncMode, SyncPipeline, SyncRepo, SyncRun,
    SyncRunCompletion, SyncRunStatus,
};
use chrono::{SecondsFormat, Utc};
use futures_util::TryStreamExt;
use sqlx::postgres::PgConnection;
use sqlx::{AssertSqlSafe, Connection};

use crate::clickhouse_writer::{staging_table_name, ClickHouseWriter};
use crate::error::SyncError;
use crate::pg_reader::{
    advance_cursor_if_greater, bind_cursor_params, build_full_snapshot_sql,
    build_incremental_window_sql, build_null_cursor_count_sql, introspect_pg_table_on_conn,
    map_engine_error, open_pg_connection, PgBatchBuilder,
};
use crate::schema::{build_create_table_ddl, evaluate_schema_drift, ColumnSnapshot, DriftDecision};
use crate::types::{map_pg_columns, MappedColumn};

/// Format the current UTC time uniformly for `calma-store` (`Millis`, `Z`).
fn now_rfc3339_millis() -> String {
    Utc::now().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn sanitize_with_secrets(msg: &str, secrets: &[SecretString]) -> String {
    let mut out = msg.to_string();
    let mut applied = false;
    for secret in secrets {
        let raw = secret.expose();
        if !raw.is_empty() {
            out = sanitize_error_with_secret(&out, raw);
            applied = true;
        }
    }
    if !applied {
        out = sanitize_error_with_secret(&out, "");
    }
    out
}

#[derive(Debug, Default)]
struct RunProgress {
    rows_read: i64,
    rows_written: i64,
    bytes_written: i64,
    rows_skipped_null_cursor: i64,
}

struct RunOutcome {
    status: SyncRunStatus,
    cursor_after: Option<String>,
    error_summary: Option<String>,
    target_schema_snapshot_json: Option<String>,
}

/// Orchestrates a single claimed [`SyncRun`] from PostgreSQL to ClickHouse.
pub struct SyncExecutor<S>
where
    S: SyncRepo + ConnectorRepo + Send + Sync + 'static,
{
    store: Arc<S>,
    cipher: Arc<SecretCipher>,
    allowlist: Option<HostAllowlist>,
}

impl<S> SyncExecutor<S>
where
    S: SyncRepo + ConnectorRepo + Send + Sync + 'static,
{
    /// Construct a new executor sharing the metadata store, secret cipher, and
    /// optional outbound host allowlist.
    pub fn new(store: Arc<S>, cipher: Arc<SecretCipher>, allowlist: Option<HostAllowlist>) -> Self {
        Self {
            store,
            cipher,
            allowlist,
        }
    }

    async fn complete_run(&self, completion: &SyncRunCompletion) -> Result<(), SyncError> {
        match self.store.complete_sync_run(completion).await {
            Ok(()) => Ok(()),
            Err(api_err) if api_err.status == 409 => {
                // Another path (e.g. stale-run reaper marking WORKER_LOST) already
                // moved this run to a terminal state; never retry or overwrite.
                tracing::warn!(
                    run_id = %completion.run_id,
                    attempted_status = %completion.status.as_str(),
                    "sync run already terminal (409); ignoring duplicate completion"
                );
                Ok(())
            }
            Err(api_err) => Err(SyncError::Store(api_err.message)),
        }
    }

    async fn check_run_lease(&self, run: &SyncRun) -> Result<bool, SyncError> {
        let current = self
            .store
            .get_sync_run(&run.id)
            .await
            .map_err(|e| SyncError::Store(e.message))?;
        Ok(matches!(
            current,
            Some(row) if row.status == SyncRunStatus::Running && row.worker_id == run.worker_id
        ))
    }

    /// Execute `run` end-to-end and always record its terminal status via
    /// `SyncRepo::complete_sync_run` (treating `409 Conflict` as already finalized,
    /// and skipping completion if a `full_snapshot` aborted due to lease loss).
    pub async fn execute_run(&self, run: &SyncRun) -> Result<(), SyncError> {
        let mut progress = RunProgress::default();
        let mut secrets = Vec::new();

        match self.run_inner(run, &mut progress, &mut secrets).await {
            Ok(Some(outcome)) => {
                let completion = SyncRunCompletion {
                    run_id: run.id.clone(),
                    status: outcome.status,
                    rows_read: progress.rows_read,
                    rows_written: progress.rows_written,
                    bytes_written: progress.bytes_written,
                    rows_skipped_null_cursor: progress.rows_skipped_null_cursor,
                    cursor_after: outcome.cursor_after,
                    error_summary: outcome.error_summary,
                    error_class: (outcome.status == SyncRunStatus::PausedSchemaDrift)
                        .then_some(SyncErrorClass::SchemaDrift),
                    target_schema_snapshot_json: outcome.target_schema_snapshot_json,
                    finished_at: now_rfc3339_millis(),
                };
                self.complete_run(&completion).await
            }
            Ok(None) => Ok(()),
            Err(err) => {
                let sanitized = sanitize_with_secrets(&err.to_string(), &secrets);
                let completion = SyncRunCompletion {
                    run_id: run.id.clone(),
                    status: SyncRunStatus::Failed,
                    rows_read: progress.rows_read,
                    rows_written: progress.rows_written,
                    bytes_written: progress.bytes_written,
                    rows_skipped_null_cursor: progress.rows_skipped_null_cursor,
                    cursor_after: None,
                    error_summary: Some(sanitized.clone()),
                    error_class: Some(err.class()),
                    target_schema_snapshot_json: None,
                    finished_at: now_rfc3339_millis(),
                };
                self.complete_run(&completion).await?;
                Err(match err {
                    SyncError::Validation(_) => SyncError::Validation(sanitized),
                    SyncError::UnsupportedColumns(cols) => SyncError::UnsupportedColumns(cols),
                    SyncError::SchemaDrift(report) => SyncError::SchemaDrift(report),
                    SyncError::Connection(_) => SyncError::Connection(sanitized),
                    SyncError::Authentication(_) => SyncError::Authentication(sanitized),
                    SyncError::Upstream(_) => SyncError::Upstream(sanitized),
                    SyncError::Store(_) => SyncError::Store(sanitized),
                })
            }
        }
    }

    async fn record_added_column(
        &self,
        run: &SyncRun,
        column: &MappedColumn,
    ) -> Result<(), SyncError> {
        self.store
            .record_added_column(&run.id, &column.name, &column.clickhouse_type)
            .await
            .map_err(|e| SyncError::Store(e.message))
    }

    async fn load_connector(
        &self,
        id: &str,
        expected_type: &str,
        label: &str,
    ) -> Result<ConnectorRecord, SyncError> {
        let connector = self
            .store
            .get_connector(id)
            .await
            .map_err(|e| SyncError::Store(e.message))?
            .ok_or_else(|| SyncError::Validation(format!("{label} connector '{id}' not found")))?;
        if connector.connector_type != expected_type {
            return Err(SyncError::Validation(format!(
                "{label} connector '{id}' must be '{expected_type}', got '{}'",
                connector.connector_type
            )));
        }
        Ok(connector)
    }

    async fn run_inner(
        &self,
        run: &SyncRun,
        progress: &mut RunProgress,
        secrets: &mut Vec<SecretString>,
    ) -> Result<Option<RunOutcome>, SyncError> {
        if run.run_seq < 0 {
            return Err(SyncError::Validation(
                "run_seq must be non-negative".to_string(),
            ));
        }

        let pipeline = self
            .store
            .get_sync_pipeline(&run.pipeline_id)
            .await
            .map_err(|e| SyncError::Store(e.message))?
            .ok_or_else(|| {
                SyncError::Validation(format!("sync pipeline '{}' not found", run.pipeline_id))
            })?;

        if pipeline.batch_size <= 0 {
            return Err(SyncError::Validation(
                "batchSize must be a positive integer".to_string(),
            ));
        }
        let batch_size = usize::try_from(pipeline.batch_size)
            .map_err(|_| SyncError::Validation("batchSize out of range".to_string()))?;

        let source_conn = self
            .load_connector(&pipeline.source_connector_id, "postgres", "source")
            .await?;
        let target_conn = self
            .load_connector(&pipeline.target_connector_id, "clickhouse", "target")
            .await?;

        let pg_secret = decrypt_secret(&self.cipher, &source_conn).map_err(map_engine_error)?;
        secrets.push(pg_secret.clone());
        let ch_secret = decrypt_secret(&self.cipher, &target_conn).map_err(map_engine_error)?;
        secrets.push(ch_secret.clone());

        let writer =
            ClickHouseWriter::new(&target_conn, ch_secret.clone(), self.allowlist.as_ref())?;
        let mut pg_conn =
            open_pg_connection(&source_conn, pg_secret.expose(), self.allowlist.as_ref()).await?;

        let result = self
            .run_with_connections(
                run,
                &pipeline,
                &mut pg_conn,
                pg_secret.expose(),
                &writer,
                batch_size,
                progress,
            )
            .await;

        let _ = pg_conn.close().await;
        // Before the run turns terminal, so "success" means the table is visible.
        if let Ok(Some(outcome)) = &result {
            if outcome.status == SyncRunStatus::Success {
                self.refresh_stale_catalog(&pipeline, &target_conn, ch_secret, outcome)
                    .await;
            }
        }
        result
    }

    /// Reads the target tables again if the catalog misses the table or one of its
    /// columns (`Spec 02 FR-17`). Discovery sees only the database of the connector.
    async fn refresh_stale_catalog(
        &self,
        pipeline: &SyncPipeline,
        target: &ConnectorRecord,
        secret: SecretString,
        outcome: &RunOutcome,
    ) {
        let database = target.database_name.as_deref().unwrap_or_default().trim();
        if !database.is_empty() && database != pipeline.target_database {
            return;
        }
        let columns: Vec<ColumnSnapshot> = outcome
            .target_schema_snapshot_json
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
            .unwrap_or_default();
        let known = match self.store.list_discovered_tables(&target.id).await {
            Ok(tables) => tables.iter().any(|table| {
                table.schema_name == pipeline.target_database
                    && table.name == pipeline.target_table
                    && columns
                        .iter()
                        .all(|c| table.columns.iter().any(|known| known.name == c.name))
            }),
            Err(err) => {
                tracing::warn!(connector_id = %target.id, error = %err, "failed to read the catalog");
                return;
            }
        };
        if !known {
            refresh_catalog(
                self.store.as_ref(),
                target,
                secret,
                self.allowlist.as_ref(),
                &now_rfc3339_millis(),
            )
            .await;
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_with_connections(
        &self,
        run: &SyncRun,
        pipeline: &SyncPipeline,
        pg_conn: &mut PgConnection,
        pg_secret: &str,
        writer: &ClickHouseWriter,
        batch_size: usize,
        progress: &mut RunProgress,
    ) -> Result<Option<RunOutcome>, SyncError> {
        let source_cols = introspect_pg_table_on_conn(
            pg_conn,
            pg_secret,
            &pipeline.source_schema,
            &pipeline.source_table,
        )
        .await?;
        let mapped_cols = map_pg_columns(&source_cols, &pipeline.exclude_columns)?;

        // Validate identifiers, primary key presence, non-nullability, and system columns early.
        let _ = build_create_table_ddl(
            &pipeline.target_database,
            &pipeline.target_table,
            &mapped_cols,
            &pipeline.primary_key,
        )?;

        let prev_snapshot: Option<Vec<ColumnSnapshot>> = pipeline
            .target_schema_snapshot_json
            .as_deref()
            .map(|raw| {
                serde_json::from_str(raw).map_err(|e| {
                    SyncError::Validation(format!("invalid target_schema_snapshot_json: {e}"))
                })
            })
            .transpose()?;

        let pending_add_columns = match evaluate_schema_drift(
            prev_snapshot.as_deref(),
            &mapped_cols,
            pipeline.schema_policy,
        ) {
            DriftDecision::NoChange => None,
            DriftDecision::AddColumns(added) => Some(added),
            DriftDecision::Pause(report) => {
                let report_json = serde_json::to_string(&report).map_err(|e| {
                    SyncError::Upstream(format!("failed to serialize drift report: {e}"))
                })?;
                return Ok(Some(RunOutcome {
                    status: SyncRunStatus::PausedSchemaDrift,
                    cursor_after: None,
                    error_summary: Some(report_json),
                    target_schema_snapshot_json: None,
                }));
            }
        };

        let new_snapshot: Vec<ColumnSnapshot> =
            mapped_cols.iter().map(ColumnSnapshot::from).collect();
        let new_snapshot_json = serde_json::to_string(&new_snapshot).map_err(|e| {
            SyncError::Upstream(format!("failed to serialize schema snapshot: {e}"))
        })?;

        match pipeline.mode {
            SyncMode::FullSnapshot => {
                let outcome = self
                    .execute_full_snapshot(
                        run,
                        pipeline,
                        pg_conn,
                        pg_secret,
                        writer,
                        &mapped_cols,
                        batch_size,
                        new_snapshot_json,
                        progress,
                    )
                    .await?;
                // The swap put the new columns into the target.
                if outcome.is_some() {
                    for column in pending_add_columns.iter().flatten() {
                        self.record_added_column(run, column).await?;
                    }
                }
                Ok(outcome)
            }
            SyncMode::Incremental => self
                .execute_incremental(
                    run,
                    pipeline,
                    pg_conn,
                    pg_secret,
                    writer,
                    &mapped_cols,
                    pending_add_columns.as_deref(),
                    batch_size,
                    new_snapshot_json,
                    progress,
                )
                .await
                .map(Some),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_full_snapshot(
        &self,
        run: &SyncRun,
        pipeline: &SyncPipeline,
        pg_conn: &mut PgConnection,
        pg_secret: &str,
        writer: &ClickHouseWriter,
        mapped_cols: &[MappedColumn],
        batch_size: usize,
        new_snapshot_json: String,
        progress: &mut RunProgress,
    ) -> Result<Option<RunOutcome>, SyncError> {
        writer
            .ensure_atomic_database(&pipeline.target_database)
            .await?;

        let staging = staging_table_name(&pipeline.target_table, run.run_seq)?;
        let snapshot_sql =
            build_full_snapshot_sql(&pipeline.source_schema, &pipeline.source_table, mapped_cols)?;
        let cursor_spec = match (&pipeline.cursor_column, pipeline.cursor_type) {
            (Some(col), Some(ct)) => Some((col.as_str(), ct)),
            _ => None,
        };
        let mut builder = PgBatchBuilder::new(mapped_cols, run.run_seq, cursor_spec)?;

        // In full_snapshot, the new staging table is created directly from
        // `mapped_cols` (already containing any auto-added columns), keeping the
        // live target schema and data untouched if streaming fails mid-run.
        writer
            .create_table_if_not_exists(
                &pipeline.target_database,
                &staging,
                mapped_cols,
                &pipeline.primary_key,
            )
            .await?;

        let stream_res: Result<(), SyncError> = async {
            let mut tx = pg_conn
                .begin_with("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
                .await
                .map_err(|e| {
                    map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret))
                })?;
            sqlx::query("SET LOCAL TimeZone = 'UTC'")
                .execute(&mut *tx)
                .await
                .map_err(|e| {
                    map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret))
                })?;

            {
                let mut stream = sqlx::query(AssertSqlSafe(snapshot_sql))
                    .persistent(false)
                    .fetch(&mut *tx);

                while let Some(row) = stream.try_next().await.map_err(|e| {
                    map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret))
                })? {
                    builder.append_pg_row(&row, pg_secret)?;
                    progress.rows_read += 1;
                    if builder.len() >= batch_size {
                        flush_batch(
                            &mut builder,
                            writer,
                            &pipeline.target_database,
                            &staging,
                            progress,
                        )
                        .await?;
                    }
                }
            }

            flush_batch(
                &mut builder,
                writer,
                &pipeline.target_database,
                &staging,
                progress,
            )
            .await?;

            let _ = tx.rollback().await;
            Ok(())
        }
        .await;

        if let Err(err) = stream_res {
            let _ = writer
                .drop_table_if_exists(&pipeline.target_database, &staging)
                .await;
            return Err(err);
        }

        // Fence before `EXCHANGE TABLES`: if this run was reaped or reassigned
        // while streaming, never replace the live target with stale data.
        match self.check_run_lease(run).await {
            Ok(true) => {}
            Ok(false) => {
                let _ = writer
                    .drop_table_if_exists(&pipeline.target_database, &staging)
                    .await;
                tracing::warn!(
                    run_id = %run.id,
                    worker_id = ?run.worker_id,
                    staging_table = %staging,
                    "sync run lease lost before full_snapshot swap; aborted swap and dropped staging table"
                );
                return Ok(None);
            }
            Err(err) => {
                let _ = writer
                    .drop_table_if_exists(&pipeline.target_database, &staging)
                    .await;
                return Err(err);
            }
        }

        // `Err(_)` means the live target was NOT replaced -> clean up staging and fail.
        // `Ok(Some(warning))` means the swap COMMITTED -> complete as Success with warning.
        let swap_warning = match writer
            .swap_staging_table(&pipeline.target_database, &pipeline.target_table, &staging)
            .await
        {
            Ok(warning) => warning,
            Err(err) => {
                let _ = writer
                    .drop_table_if_exists(&pipeline.target_database, &staging)
                    .await;
                return Err(err);
            }
        };

        let cursor_after = match (progress.rows_written > 0, pipeline.cursor_type) {
            (true, Some(cursor_type)) => advance_cursor_if_greater(
                cursor_type,
                pipeline.last_cursor_value.as_deref(),
                builder.max_cursor_string().as_deref(),
            )?,
            _ => None,
        };

        Ok(Some(RunOutcome {
            status: SyncRunStatus::Success,
            cursor_after,
            error_summary: swap_warning,
            target_schema_snapshot_json: Some(new_snapshot_json),
        }))
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_incremental(
        &self,
        run: &SyncRun,
        pipeline: &SyncPipeline,
        pg_conn: &mut PgConnection,
        pg_secret: &str,
        writer: &ClickHouseWriter,
        mapped_cols: &[MappedColumn],
        pending_add_columns: Option<&[MappedColumn]>,
        batch_size: usize,
        new_snapshot_json: String,
        progress: &mut RunProgress,
    ) -> Result<RunOutcome, SyncError> {
        let cursor_column = pipeline.cursor_column.as_deref().ok_or_else(|| {
            SyncError::Validation("incremental pipeline requires cursorColumn".to_string())
        })?;
        let cursor_type = pipeline.cursor_type.ok_or_else(|| {
            SyncError::Validation("incremental pipeline requires cursorType".to_string())
        })?;

        let null_count_sql = build_null_cursor_count_sql(
            &pipeline.source_schema,
            &pipeline.source_table,
            cursor_column,
        )?;
        let window = build_incremental_window_sql(
            &pipeline.source_schema,
            &pipeline.source_table,
            mapped_cols,
            &pipeline.primary_key,
            cursor_column,
            cursor_type,
            pipeline.last_cursor_value.as_deref(),
            pipeline.cursor_lookback_seconds,
            pipeline.cursor_safety_lag_seconds,
        )?;

        let mut builder =
            PgBatchBuilder::new(mapped_cols, run.run_seq, Some((cursor_column, cursor_type)))?;

        if let Some(added) = pending_add_columns {
            if writer
                .table_exists(&pipeline.target_database, &pipeline.target_table)
                .await?
            {
                for column in added {
                    // `IF NOT EXISTS` also succeeds when an earlier, failed run
                    // added the column; only the run that adds it records it.
                    if writer
                        .column_exists(
                            &pipeline.target_database,
                            &pipeline.target_table,
                            &column.name,
                        )
                        .await?
                    {
                        continue;
                    }
                    writer
                        .apply_add_columns(
                            &pipeline.target_database,
                            &pipeline.target_table,
                            std::slice::from_ref(column),
                        )
                        .await?;
                    self.record_added_column(run, column).await?;
                }
            }
        }
        writer
            .create_table_if_not_exists(
                &pipeline.target_database,
                &pipeline.target_table,
                mapped_cols,
                &pipeline.primary_key,
            )
            .await?;

        let mut tx = pg_conn
            .begin_with("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY")
            .await
            .map_err(|e| map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret)))?;
        sqlx::query("SET LOCAL TimeZone = 'UTC'")
            .execute(&mut *tx)
            .await
            .map_err(|e| map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret)))?;

        let skipped: i64 = sqlx::query_scalar(AssertSqlSafe(null_count_sql))
            .fetch_one(&mut *tx)
            .await
            .map_err(|e| map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret)))?;
        progress.rows_skipped_null_cursor = skipped;

        {
            let query = bind_cursor_params(
                sqlx::query(AssertSqlSafe(window.sql.as_str())).persistent(false),
                &window.params,
            );
            let mut stream = query.fetch(&mut *tx);

            while let Some(row) = stream.try_next().await.map_err(|e| {
                map_engine_error(calma_connector::postgres::map_pg_error(e, pg_secret))
            })? {
                builder.append_pg_row(&row, pg_secret)?;
                progress.rows_read += 1;
                if builder.len() >= batch_size {
                    flush_batch(
                        &mut builder,
                        writer,
                        &pipeline.target_database,
                        &pipeline.target_table,
                        progress,
                    )
                    .await?;
                }
            }
        }

        flush_batch(
            &mut builder,
            writer,
            &pipeline.target_database,
            &pipeline.target_table,
            progress,
        )
        .await?;

        let _ = tx.rollback().await;

        // `EC-6`: preserve `last_cursor_value` when 0 rows were written or when
        // the lookback window only saw rows at or below the existing watermark.
        let cursor_after = if progress.rows_written > 0 {
            advance_cursor_if_greater(
                cursor_type,
                pipeline.last_cursor_value.as_deref(),
                builder.max_cursor_string().as_deref(),
            )?
        } else {
            None
        };

        Ok(RunOutcome {
            status: SyncRunStatus::Success,
            cursor_after,
            error_summary: None,
            target_schema_snapshot_json: Some(new_snapshot_json),
        })
    }
}

async fn flush_batch(
    builder: &mut PgBatchBuilder,
    writer: &ClickHouseWriter,
    database: &str,
    table: &str,
    progress: &mut RunProgress,
) -> Result<(), SyncError> {
    if let Some(batch) = builder.flush()? {
        let rows = batch.num_rows() as i64;
        let bytes = writer.insert_arrow_batch(database, table, &batch).await?;
        drop(batch);
        progress.rows_written += rows;
        progress.bytes_written += bytes as i64;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use async_trait::async_trait;
    use calma_core::{ApiError, ErrorCode};
    use calma_store::DiscoveredTable;

    use super::*;

    #[derive(Default)]
    struct RecordingStore {
        completions: Mutex<Vec<SyncRunCompletion>>,
        complete_conflict: bool,
        current_run: Mutex<Option<SyncRun>>,
    }

    #[async_trait]
    impl SyncRepo for RecordingStore {
        async fn create_sync_pipeline(&self, _: &SyncPipeline) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn get_sync_pipeline(&self, _: &str) -> Result<Option<SyncPipeline>, ApiError> {
            Ok(None)
        }
        async fn list_sync_pipelines(&self) -> Result<Vec<SyncPipeline>, ApiError> {
            unimplemented!()
        }
        async fn list_sync_pipelines_for_connector(
            &self,
            _: &str,
        ) -> Result<Vec<String>, ApiError> {
            unimplemented!()
        }
        async fn update_sync_pipeline(&self, _: &SyncPipeline, _: &str) -> Result<bool, ApiError> {
            unimplemented!()
        }
        async fn delete_sync_pipeline(&self, _: &str, _: &str) -> Result<bool, ApiError> {
            unimplemented!()
        }
        async fn enqueue_sync_run(&self, _: &str, _: &str, _: &str) -> Result<SyncRun, ApiError> {
            unimplemented!()
        }
        async fn claim_next_queued_run(
            &self,
            _: &str,
            _: &str,
        ) -> Result<Option<SyncRun>, ApiError> {
            unimplemented!()
        }
        async fn heartbeat_sync_run(&self, _: &str, _: &str, _: &str) -> Result<bool, ApiError> {
            unimplemented!()
        }
        async fn reap_stale_runs(&self, _: &str, _: &str) -> Result<Vec<String>, ApiError> {
            unimplemented!()
        }
        async fn complete_sync_run(&self, completion: &SyncRunCompletion) -> Result<(), ApiError> {
            self.completions.lock().unwrap().push(completion.clone());
            if self.complete_conflict {
                return Err(ApiError::new(
                    409,
                    ErrorCode::Conflict,
                    "sync run already terminal",
                ));
            }
            Ok(())
        }
        async fn record_added_column(&self, _: &str, _: &str, _: &str) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn get_sync_run(&self, _: &str) -> Result<Option<SyncRun>, ApiError> {
            Ok(self.current_run.lock().unwrap().clone())
        }
        async fn list_sync_runs(&self, _: &str, _: i64) -> Result<Vec<SyncRun>, ApiError> {
            unimplemented!()
        }
        async fn has_active_sync_run(&self, _: &str) -> Result<bool, ApiError> {
            unimplemented!()
        }
    }

    #[async_trait]
    impl ConnectorRepo for RecordingStore {
        async fn create_connector(&self, _: &ConnectorRecord) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn get_connector(&self, _: &str) -> Result<Option<ConnectorRecord>, ApiError> {
            Ok(None)
        }
        async fn list_connectors(&self) -> Result<Vec<ConnectorRecord>, ApiError> {
            unimplemented!()
        }
        async fn update_connector(&self, _: &ConnectorRecord, _: &str) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn set_connector_status(
            &self,
            _: &str,
            _: Option<&str>,
            _: &str,
        ) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn register_uploaded_table(
            &self,
            _: &DiscoveredTable,
            _: &str,
        ) -> Result<Option<String>, ApiError> {
            unimplemented!()
        }
        async fn delete_connector(&self, _: &str, _: &str) -> Result<bool, ApiError> {
            unimplemented!()
        }
        async fn replace_discovered_tables(
            &self,
            _: &str,
            _: &[DiscoveredTable],
        ) -> Result<(), ApiError> {
            unimplemented!()
        }
        async fn list_discovered_tables(&self, _: &str) -> Result<Vec<DiscoveredTable>, ApiError> {
            unimplemented!()
        }
        async fn set_table_queryable(
            &self,
            _: &str,
            _: &str,
            _: bool,
            _: &str,
        ) -> Result<bool, ApiError> {
            unimplemented!()
        }
    }

    fn sample_run() -> SyncRun {
        SyncRun {
            id: "run-1".to_string(),
            pipeline_id: "missing-pipe".to_string(),
            run_seq: 1,
            status: SyncRunStatus::Running,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            worker_id: Some("w1".to_string()),
            heartbeat_at: Some("2026-12-21T00:00:00.000Z".to_string()),
            cursor_before: None,
            cursor_after: None,
            error_summary: None,
            triggered_by: "user-1".to_string(),
            started_at: Some("2026-12-21T00:00:00.000Z".to_string()),
            finished_at: None,
            created_at: "2026-12-21T00:00:00.000Z".to_string(),
        }
    }

    #[test]
    fn sanitize_with_secrets_redacts_multiple_secrets_and_urls() {
        let s1 = SecretString::new("pg-super-secret");
        let s2 = SecretString::new("ch-top-secret");
        let raw = "pg=pg-super-secret ch=ch-top-secret http://u:p@host/?password=xyz";
        let sanitized = sanitize_with_secrets(raw, &[s1, s2]);
        assert!(!sanitized.contains("pg-super-secret"), "{sanitized}");
        assert!(!sanitized.contains("ch-top-secret"), "{sanitized}");
        assert!(!sanitized.contains("xyz"), "{sanitized}");
        assert!(sanitized.contains("[REDACTED]"), "{sanitized}");
    }

    #[tokio::test]
    async fn execute_run_records_failed_status_with_millis_timestamp_and_ignores_409() {
        let store = Arc::new(RecordingStore::default());
        let cipher = Arc::new(SecretCipher::from_key_bytes([7u8; 32]));
        let exec = SyncExecutor::new(store.clone(), cipher.clone(), None);

        let err = exec
            .execute_run(&sample_run())
            .await
            .expect_err("missing pipeline should fail");
        assert!(matches!(err, SyncError::Validation(_)));

        {
            let completions = store.completions.lock().unwrap();
            assert_eq!(completions.len(), 1);
            assert_eq!(completions[0].status, SyncRunStatus::Failed);
            assert!(completions[0].cursor_after.is_none());
            assert!(completions[0].target_schema_snapshot_json.is_none());
            assert!(completions[0].finished_at.ends_with('Z'));
            assert!(
                completions[0].finished_at.len() == 24,
                "expected RFC3339 millis UTC timestamp, got {}",
                completions[0].finished_at
            );
        }

        let conflict_store = Arc::new(RecordingStore {
            completions: Mutex::new(Vec::new()),
            complete_conflict: true,
            current_run: Mutex::new(None),
        });
        let conflict_exec = SyncExecutor::new(conflict_store.clone(), cipher, None);
        let completion = SyncRunCompletion {
            run_id: "run-1".to_string(),
            status: SyncRunStatus::Success,
            rows_read: 0,
            rows_written: 0,
            bytes_written: 0,
            rows_skipped_null_cursor: 0,
            cursor_after: None,
            error_summary: None,
            error_class: None,
            target_schema_snapshot_json: None,
            finished_at: now_rfc3339_millis(),
        };
        conflict_exec
            .complete_run(&completion)
            .await
            .expect("409 on complete_sync_run must be ignored cleanly");
        assert_eq!(conflict_store.completions.lock().unwrap().len(), 1);
    }

    #[tokio::test]
    async fn check_run_lease_rejects_missing_terminal_or_reassigned_runs() {
        let store = Arc::new(RecordingStore::default());
        let cipher = Arc::new(SecretCipher::from_key_bytes([7u8; 32]));
        let exec = SyncExecutor::new(store.clone(), cipher, None);
        let run = sample_run();

        // Missing row -> lease lost.
        assert!(!exec.check_run_lease(&run).await.unwrap());

        // Same worker and Running -> lease held.
        *store.current_run.lock().unwrap() = Some(run.clone());
        assert!(exec.check_run_lease(&run).await.unwrap());

        // Reaped as Failed (WORKER_LOST) -> lease lost.
        let mut reaped = run.clone();
        reaped.status = SyncRunStatus::Failed;
        reaped.error_summary = Some("WORKER_LOST".to_string());
        *store.current_run.lock().unwrap() = Some(reaped);
        assert!(!exec.check_run_lease(&run).await.unwrap());

        // Reassigned to another worker -> lease lost.
        let mut reassigned = run.clone();
        reassigned.worker_id = Some("w2".to_string());
        *store.current_run.lock().unwrap() = Some(reassigned);
        assert!(!exec.check_run_lease(&run).await.unwrap());
    }

    #[test]
    fn advance_cursor_if_greater_prevents_regression_and_advances_monotonically() {
        use calma_store::CursorType;

        // No previous cursor -> advances to observed; None observed -> None.
        assert_eq!(
            advance_cursor_if_greater(CursorType::Int64, None, Some("100")).unwrap(),
            Some("100".to_string())
        );
        assert_eq!(
            advance_cursor_if_greater(CursorType::Int64, Some("100"), None).unwrap(),
            None
        );

        // Int64: numeric comparison, no regression on lower or equal value.
        assert_eq!(
            advance_cursor_if_greater(CursorType::Int64, Some("100"), Some("95")).unwrap(),
            None
        );
        assert_eq!(
            advance_cursor_if_greater(CursorType::Int64, Some("100"), Some("100")).unwrap(),
            None
        );
        assert_eq!(
            advance_cursor_if_greater(CursorType::Int64, Some("9"), Some("10")).unwrap(),
            Some("10".to_string())
        );

        // Timestamp: instant comparison across offsets and fractional seconds.
        assert_eq!(
            advance_cursor_if_greater(
                CursorType::Timestamp,
                Some("2026-12-21T10:00:00.500000Z"),
                Some("2026-12-21T09:58:00.000000Z"),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            advance_cursor_if_greater(
                CursorType::Timestamp,
                Some("2026-12-21T10:00:00.500000Z"),
                Some("2026-12-21T10:00:00.500000Z"),
            )
            .unwrap(),
            None
        );
        assert_eq!(
            advance_cursor_if_greater(
                CursorType::Timestamp,
                Some("2026-12-21T10:00:00.500000Z"),
                Some("2026-12-21T10:00:01.000001Z"),
            )
            .unwrap(),
            Some("2026-12-21T10:00:01.000001Z".to_string())
        );

        // Text: no regression when lower/equal, advances when greater.
        assert_eq!(
            advance_cursor_if_greater(CursorType::Text, Some("m"), Some("a")).unwrap(),
            None
        );
        assert_eq!(
            advance_cursor_if_greater(CursorType::Text, Some("m"), Some("z")).unwrap(),
            Some("z".to_string())
        );
    }
}
