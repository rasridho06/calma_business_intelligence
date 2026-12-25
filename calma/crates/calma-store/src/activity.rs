//! Reads the change and run history (`Spec 01B FR-11`).
//!
//! These are the only queries that also return deleted objects.

use std::collections::HashMap;

use async_trait::async_trait;
use calma_core::ApiError;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row, Sqlite, SqliteConnection};

use crate::models::{
    ActivityUser, ChangeFilter, ChangeRow, FireFilter, FireRow, FireRunRow, RunFilter, RunKind,
    RunRow, RunSchedule,
};
use crate::sqlite::{db_error, SqliteStore};
use crate::traits::ActivityRepo;

/// Every other action is a run, a test, a sign-in, or a change of a user.
const CHANGES_ONLY: &str = "action IN (
    'connector.create', 'connector.update', 'connector.delete', 'connector.upload',
    'connector.table.toggle',
    'sync_pipeline.create', 'sync_pipeline.update', 'sync_pipeline.delete',
    'dbt_project.create', 'dbt_project.update', 'dbt_project.delete',
    'dbt_project.upload_bundle', 'dbt_project.import_artifacts',
    'schedule.create', 'schedule.update', 'schedule.delete')";

fn user_from_row(row: &SqliteRow) -> Result<Option<ActivityUser>, sqlx::Error> {
    let id: Option<String> = row.try_get("user_id")?;
    id.map(|id| {
        Ok(ActivityUser {
            id,
            name: row.try_get("user_name")?,
            disabled: row.try_get("user_disabled")?,
        })
    })
    .transpose()
}

fn change_from_row(row: &SqliteRow) -> Result<ChangeRow, sqlx::Error> {
    Ok(ChangeRow {
        seq: row.try_get("seq")?,
        id: row.try_get("id")?,
        created_at: row.try_get("created_at")?,
        user: user_from_row(row)?,
        action: row.try_get("action")?,
        target_type: row.try_get("target_type")?,
        target_id: row.try_get("target_id")?,
        target_name: row.try_get("target_name")?,
        target_deleted: row.try_get("target_deleted")?,
        details_json: row.try_get("details_json")?,
    })
}

fn kind_from_row(row: &SqliteRow) -> Result<RunKind, sqlx::Error> {
    let kind: String = row.try_get("kind")?;
    Ok(if kind == "sync" {
        RunKind::Sync
    } else {
        RunKind::Dbt
    })
}

fn run_from_row(row: &SqliteRow) -> Result<RunRow, sqlx::Error> {
    let schedule = match row.try_get::<Option<String>, _>("schedule_fire_id")? {
        None => None,
        Some(fire_id) => Some(RunSchedule {
            id: row.try_get("schedule_id")?,
            name: row.try_get("schedule_name")?,
            deleted: row.try_get("schedule_deleted")?,
            fire_id,
            attempt: row.try_get("schedule_attempt")?,
        }),
    };
    Ok(RunRow {
        kind: kind_from_row(row)?,
        id: row.try_get("id")?,
        process_id: row.try_get("process_id")?,
        process_name: row.try_get("process_name")?,
        process_deleted: row.try_get("process_deleted")?,
        run_seq: row.try_get("run_seq")?,
        status: row.try_get("status")?,
        started_by: user_from_row(row)?.ok_or(sqlx::Error::RowNotFound)?,
        created_at: row.try_get("created_at")?,
        started_at: row.try_get("started_at")?,
        finished_at: row.try_get("finished_at")?,
        error_summary: row.try_get("error_summary")?,
        definition_json: row.try_get("definition_json")?,
        rows_read: row.try_get("rows_read")?,
        rows_written: row.try_get("rows_written")?,
        bytes_written: row.try_get("bytes_written")?,
        cursor_before: row.try_get("cursor_before")?,
        cursor_after: row.try_get("cursor_after")?,
        added_columns_json: row.try_get("added_columns_json")?,
        command: row.try_get("command")?,
        models_succeeded: row.try_get("models_succeeded")?,
        models_failed: row.try_get("models_failed")?,
        tests_passed: row.try_get("tests_passed")?,
        tests_failed: row.try_get("tests_failed")?,
        schedule,
    })
}

/// The columns that only one kind of run has are zero or null for the other.
const SYNC_RUNS: &str = "
    SELECT 'sync' AS kind, r.id, r.pipeline_id AS process_id,
           COALESCE(p.deleted_name, p.name) AS process_name,
           p.deleted_at IS NOT NULL AS process_deleted,
           r.run_seq, r.status, r.triggered_by, r.created_at, r.started_at, r.finished_at,
           r.error_summary, r.definition_json, r.schedule_fire_id, r.schedule_attempt,
           r.rows_read, r.rows_written, r.bytes_written, r.cursor_before, r.cursor_after,
           r.added_columns_json, '' AS command, 0 AS models_succeeded, 0 AS models_failed,
           0 AS tests_passed, 0 AS tests_failed
    FROM sync_runs r CROSS JOIN sync_pipelines p ON p.id = r.pipeline_id
    WHERE 1 = 1";

const DBT_RUNS: &str = "
    SELECT 'dbt' AS kind, r.id, r.project_id AS process_id,
           COALESCE(p.deleted_name, p.name) AS process_name,
           p.deleted_at IS NOT NULL AS process_deleted,
           r.run_seq, r.status, r.triggered_by, r.created_at, r.started_at, r.finished_at,
           r.error_summary, r.definition_json, r.schedule_fire_id, r.schedule_attempt,
           0 AS rows_read, 0 AS rows_written, 0 AS bytes_written, NULL AS cursor_before,
           NULL AS cursor_after, '[]' AS added_columns_json, r.command, r.models_succeeded,
           r.models_failed, r.tests_passed, r.tests_failed
    FROM dbt_runs r CROSS JOIN dbt_projects p ON p.id = r.project_id
    WHERE 1 = 1";

/// Appends the filters, order, and limit of one kind of run. Each kind is
/// limited on its own, so a page never reads more than two pages of rows.
fn push_run_filter(query: &mut QueryBuilder<Sqlite>, process_column: &str, filter: &RunFilter) {
    for (condition, value) in [
        (format!(" AND {process_column} = "), &filter.process_id),
        (" AND r.status = ".to_string(), &filter.status),
        (" AND r.triggered_by = ".to_string(), &filter.user_id),
        (" AND r.created_at >= ".to_string(), &filter.from),
        (" AND r.created_at < ".to_string(), &filter.to),
    ] {
        if let Some(value) = value {
            query.push(condition).push_bind(value.clone());
        }
    }
    if let Some((created_at, id)) = &filter.before {
        query
            .push(" AND (r.created_at, r.id) < (")
            .push_bind(created_at.clone())
            .push(", ")
            .push_bind(id.clone())
            .push(")");
    }
    query
        .push(" ORDER BY r.created_at DESC, r.id DESC LIMIT ")
        .push_bind(filter.limit);
}

fn fire_from_row(row: &SqliteRow) -> Result<FireRow, sqlx::Error> {
    Ok(FireRow {
        id: row.try_get("id")?,
        schedule_id: row.try_get("schedule_id")?,
        schedule_name: row.try_get("schedule_name")?,
        schedule_deleted: row.try_get("schedule_deleted")?,
        scheduled_for: row.try_get("scheduled_for")?,
        trigger_kind: row.try_get("trigger_kind")?,
        started_by: user_from_row(row)?.ok_or(sqlx::Error::RowNotFound)?,
        status: row.try_get("status")?,
        error_code: row.try_get("error_code")?,
        runs: Vec::new(),
        created_at: row.try_get("created_at")?,
        finished_at: row.try_get("finished_at")?,
    })
}

const FIRE_RUNS: &str = "
    SELECT 'sync' AS kind, r.schedule_fire_id AS fire_id, r.id, r.pipeline_id AS target_id,
           COALESCE(p.deleted_name, p.name) AS target_name, r.schedule_attempt AS attempt,
           r.status, r.error_summary, r.error_class, r.created_at AS created_at
    FROM sync_runs r JOIN sync_pipelines p ON p.id = r.pipeline_id
    WHERE r.schedule_fire_id IN (SELECT value FROM json_each(?1))
    UNION ALL
    SELECT 'dbt', r.schedule_fire_id, r.id, r.project_id,
           COALESCE(p.deleted_name, p.name), r.schedule_attempt,
           r.status, r.error_summary, NULL, r.created_at
    FROM dbt_runs r JOIN dbt_projects p ON p.id = r.project_id
    WHERE r.schedule_fire_id IN (SELECT value FROM json_each(?1))
    ORDER BY created_at, kind DESC, target_name, attempt";

/// Reads fires with their runs, newest first. `narrow` adds conditions.
pub(crate) async fn fetch_fires(
    db: &mut SqliteConnection,
    narrow: impl FnOnce(&mut QueryBuilder<Sqlite>),
    limit: i64,
) -> Result<Vec<FireRow>, ApiError> {
    let mut query = QueryBuilder::new(
        "SELECT f.*, COALESCE(s.deleted_name, s.name) AS schedule_name,
                s.deleted_at IS NOT NULL AS schedule_deleted,
                u.id AS user_id, u.name AS user_name, u.disabled AS user_disabled
         FROM schedule_fires f
         CROSS JOIN schedules s ON s.id = f.schedule_id
         CROSS JOIN users u ON u.id = f.triggered_by
         WHERE 1 = 1",
    );
    narrow(&mut query);
    query
        .push(" ORDER BY f.created_at DESC, f.id DESC LIMIT ")
        .push_bind(limit);
    let mut fires = query
        .build()
        .fetch_all(&mut *db)
        .await
        .map_err(db_error)?
        .iter()
        .map(|row| fire_from_row(row).map_err(db_error))
        .collect::<Result<Vec<_>, _>>()?;

    let ids: Vec<&str> = fires.iter().map(|fire| fire.id.as_str()).collect();
    let rows = sqlx::query(FIRE_RUNS)
        .bind(serde_json::json!(ids).to_string())
        .fetch_all(&mut *db)
        .await
        .map_err(db_error)?;
    let mut runs: HashMap<String, Vec<FireRunRow>> = HashMap::new();
    for row in &rows {
        let fire_id: String = row.try_get("fire_id").map_err(db_error)?;
        let run = fire_run_from_row(row).map_err(db_error)?;
        runs.entry(fire_id).or_default().push(run);
    }
    for fire in &mut fires {
        fire.runs = runs.remove(&fire.id).unwrap_or_default();
    }
    Ok(fires)
}

fn fire_run_from_row(row: &SqliteRow) -> Result<FireRunRow, sqlx::Error> {
    Ok(FireRunRow {
        kind: kind_from_row(row)?,
        id: row.try_get("id")?,
        target_id: row.try_get("target_id")?,
        target_name: row.try_get("target_name")?,
        attempt: row.try_get("attempt")?,
        status: row.try_get("status")?,
        error_summary: row.try_get("error_summary")?,
        error_class: row.try_get("error_class")?,
    })
}

#[async_trait]
impl ActivityRepo for SqliteStore {
    async fn list_changes(&self, filter: &ChangeFilter) -> Result<Vec<ChangeRow>, ApiError> {
        // A table switch is stored with the table as its target. It belongs to
        // the connector, whose ID is in the details.
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT e.*, u.id AS user_id, u.name AS user_name, u.disabled AS user_disabled,
                    COALESCE(json_extract(e.details_json, '$.name'), p.deleted_name, p.name,
                             d.deleted_name, d.name, s.deleted_name, s.name,
                             c.deleted_name, c.name, e.target_id)
                        AS target_name,
                    CASE e.target_type
                        WHEN 'sync_pipeline' THEN p.id IS NULL OR p.deleted_at IS NOT NULL
                        WHEN 'dbt_project' THEN d.id IS NULL OR d.deleted_at IS NOT NULL
                        WHEN 'schedule' THEN s.id IS NULL OR s.deleted_at IS NOT NULL
                        ELSE c.id IS NULL OR c.deleted_at IS NOT NULL
                    END AS target_deleted
             FROM (SELECT rowid AS seq, id, actor_id, action, details_json, created_at,
                          CASE target_type WHEN 'data_source_table' THEN 'connector'
                               ELSE target_type END AS target_type,
                          CASE target_type WHEN 'data_source_table'
                               THEN json_extract(details_json, '$.connectorId')
                               ELSE target_id END AS target_id
                   FROM audit_events WHERE ",
        );
        query.push(CHANGES_ONLY);
        let kinds: &[&str] = match filter.target_type.as_deref() {
            Some("sync_pipeline") => &["sync_pipeline"],
            Some("dbt_project") => &["dbt_project"],
            Some("schedule") => &["schedule"],
            Some("connector") => &["connector", "data_source_table"],
            _ => &[
                "sync_pipeline",
                "dbt_project",
                "schedule",
                "connector",
                "data_source_table",
            ],
        };
        query.push(" AND (FALSE");
        for kind in kinds {
            // A type alone matches too many rows to use its index: the unary plus
            // keeps SQLite on the index of `created_at`, which needs no sorting.
            query
                .push(if filter.target_id.is_some() {
                    " OR (target_type = "
                } else {
                    " OR (+target_type = "
                })
                .push_bind(*kind);
            if let Some(id) = &filter.target_id {
                query
                    .push(if *kind == "data_source_table" {
                        " AND json_extract(details_json, '$.connectorId') = "
                    } else {
                        " AND target_id = "
                    })
                    .push_bind(id.clone());
            }
            query.push(")");
        }
        query.push(")");
        for (condition, value) in [
            (" AND actor_id = ", &filter.user_id),
            (" AND created_at >= ", &filter.from),
            (" AND created_at < ", &filter.to),
        ] {
            if let Some(value) = value {
                query.push(condition).push_bind(value.clone());
            }
        }
        if let Some((created_at, seq)) = &filter.before {
            query
                .push(" AND (created_at, rowid) < (")
                .push_bind(created_at.clone())
                .push(", ")
                .push_bind(*seq)
                .push(")");
        }
        query
            .push(" ORDER BY created_at DESC, rowid DESC LIMIT ")
            .push_bind(filter.limit)
            .push(
                ") e
             LEFT JOIN users u ON u.id = e.actor_id
             LEFT JOIN sync_pipelines p ON e.target_type = 'sync_pipeline' AND p.id = e.target_id
             LEFT JOIN dbt_projects d ON e.target_type = 'dbt_project' AND d.id = e.target_id
             LEFT JOIN schedules s ON e.target_type = 'schedule' AND s.id = e.target_id
             LEFT JOIN connectors c ON e.target_type = 'connector' AND c.id = e.target_id
             ORDER BY e.created_at DESC, e.seq DESC",
            );

        let rows = query
            .build()
            .fetch_all(self.pool())
            .await
            .map_err(db_error)?;
        rows.iter()
            .map(|row| change_from_row(row).map_err(db_error))
            .collect()
    }

    async fn list_runs(&self, filter: &RunFilter) -> Result<Vec<RunRow>, ApiError> {
        let mut query = QueryBuilder::<Sqlite>::new(
            "SELECT r.*, u.id AS user_id, u.name AS user_name, u.disabled AS user_disabled,
                    s.id AS schedule_id, COALESCE(s.deleted_name, s.name) AS schedule_name,
                    s.deleted_at IS NOT NULL AS schedule_deleted
             FROM (",
        );
        if filter.kind != Some(RunKind::Dbt) {
            query.push("SELECT * FROM (").push(SYNC_RUNS);
            push_run_filter(&mut query, "r.pipeline_id", filter);
            query.push(")");
        }
        if filter.kind.is_none() {
            query.push(" UNION ALL ");
        }
        if filter.kind != Some(RunKind::Sync) {
            query.push("SELECT * FROM (").push(DBT_RUNS);
            push_run_filter(&mut query, "r.project_id", filter);
            query.push(")");
        }
        query
            .push(
                ") r JOIN users u ON u.id = r.triggered_by
                 LEFT JOIN schedule_fires f ON f.id = r.schedule_fire_id
                 LEFT JOIN schedules s ON s.id = f.schedule_id
                 ORDER BY r.created_at DESC, r.id DESC LIMIT ",
            )
            .push_bind(filter.limit);

        let rows = query
            .build()
            .fetch_all(self.pool())
            .await
            .map_err(db_error)?;
        rows.iter()
            .map(|row| run_from_row(row).map_err(db_error))
            .collect()
    }
    async fn list_fires(&self, filter: &FireFilter) -> Result<Vec<FireRow>, ApiError> {
        let mut db = self.pool().acquire().await.map_err(db_error)?;
        let narrow = |query: &mut QueryBuilder<Sqlite>| {
            for (condition, value) in [
                (" AND f.schedule_id = ", &filter.schedule_id),
                (" AND f.status = ", &filter.status),
                (" AND f.created_at >= ", &filter.from),
                (" AND f.created_at < ", &filter.to),
            ] {
                if let Some(value) = value {
                    query.push(condition).push_bind(value.clone());
                }
            }
            if let Some((created_at, id)) = &filter.before {
                query
                    .push(" AND (f.created_at, f.id) < (")
                    .push_bind(created_at.clone())
                    .push(", ")
                    .push_bind(id.clone())
                    .push(")");
            }
        };
        fetch_fires(&mut db, narrow, filter.limit).await
    }
}
