//! Schedules and their fires (`Spec 03 FR-1`–`FR-12`).
//!
//! A fire decides and writes in one transaction that holds the write lock, so
//! several schedulers on one database never add a run twice.

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::sqlite::SqliteRow;
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::activity::fetch_fires;
use crate::alerts::create_alerts;
use crate::history::{self, Tx};
use crate::models::{
    DbtCommand, FireRow, NewDbtRun, RunKind, Schedule, ScheduleDbtTarget, ScheduleTargets,
};
use crate::sqlite::{db_error, insert_dbt_run, insert_sync_run, live_project, SqliteStore};
use crate::traits::ScheduleRepo;

/// How long a busy target may delay a run (`FR-12`).
const BUSY_LIMIT_SECS: f64 = 24.0 * 3600.0;

const SCHEDULES: &str = "
    SELECT s.*, (SELECT json_group_array(pipeline_id) FROM
                    (SELECT pipeline_id FROM schedule_syncs
                     WHERE schedule_id = s.id ORDER BY rowid)) AS sync_json
    FROM schedules s WHERE s.deleted_at IS NULL";

fn json_error(err: serde_json::Error) -> ApiError {
    ApiError::new(
        500,
        ErrorCode::InternalError,
        format!("the stored schedule is not valid JSON: {err}"),
    )
}

fn conflict(message: &str) -> ApiError {
    ApiError::new(409, ErrorCode::Conflict, message)
}

fn schedule_from_row(row: &SqliteRow) -> Result<Schedule, ApiError> {
    let text = |column: &str| row.try_get::<String, _>(column).map_err(db_error);
    let optional = |column: &str| row.try_get::<Option<String>, _>(column).map_err(db_error);
    let dbt = match optional("dbt_project_id")? {
        None => None,
        Some(project_id) => Some(ScheduleDbtTarget {
            project_id,
            command: text("dbt_command")?.parse::<DbtCommand>()?,
            select: optional("dbt_select")?,
            exclude: optional("dbt_exclude")?,
        }),
    };
    Ok(Schedule {
        id: text("id")?,
        name: text("name")?,
        description: text("description")?,
        cron: text("cron")?,
        timezone: text("timezone")?,
        targets: ScheduleTargets {
            sync_pipeline_ids: serde_json::from_str(&text("sync_json")?).map_err(json_error)?,
            dbt,
        },
        paused: row.try_get("paused").map_err(db_error)?,
        alerts_enabled: row.try_get("alerts_enabled").map_err(db_error)?,
        late_after_minutes: row.try_get("late_after_minutes").map_err(db_error)?,
        next_fire_at: optional("next_fire_at")?,
        owner_id: text("owner_id")?,
        created_at: text("created_at")?,
        updated_at: text("updated_at")?,
    })
}

async fn live_schedule<'e>(
    db: impl sqlx::Executor<'e, Database = Sqlite>,
    id: &str,
) -> Result<Option<Schedule>, ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!("{SCHEDULES} AND s.id = ?")))
        .bind(id)
        .fetch_optional(db)
        .await
        .map_err(db_error)?
        .as_ref()
        .map(schedule_from_row)
        .transpose()
}

/// Refuses a target that does not exist. A deleted target keeps its row, so the
/// foreign key alone would accept it (`FR-4`).
async fn save_targets(tx: &mut Tx<'_>, schedule: &Schedule) -> Result<(), ApiError> {
    sqlx::query("DELETE FROM schedule_syncs WHERE schedule_id = ?")
        .bind(&schedule.id)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
    for pipeline_id in &schedule.targets.sync_pipeline_ids {
        let added = sqlx::query(
            "INSERT INTO schedule_syncs (schedule_id, pipeline_id)
             SELECT ?, id FROM sync_pipelines WHERE id = ? AND deleted_at IS NULL",
        )
        .bind(&schedule.id)
        .bind(pipeline_id)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
        if added.rows_affected() == 0 {
            return Err(conflict("a sync pipeline of the schedule does not exist")
                .with_details(json!({ "syncPipelineId": pipeline_id })));
        }
    }
    if let Some(dbt) = &schedule.targets.dbt {
        if live_project(&mut **tx, &dbt.project_id).await?.is_none() {
            return Err(conflict("the dbt project of the schedule does not exist")
                .with_details(json!({ "dbtProjectId": dbt.project_id })));
        }
    }
    Ok(())
}

/// Refuses to delete a pipeline or project that a schedule or its open fire
/// uses (`FR-4`).
pub(crate) async fn ensure_unused(
    tx: &mut Tx<'_>,
    kind: RunKind,
    target_id: &str,
) -> Result<(), ApiError> {
    let sql = match kind {
        RunKind::Sync => {
            "SELECT s.id FROM schedules s
             WHERE (s.deleted_at IS NULL AND EXISTS (
                        SELECT 1 FROM schedule_syncs t
                        WHERE t.schedule_id = s.id AND t.pipeline_id = ?1))
                OR EXISTS (
                        SELECT 1 FROM schedule_fires f,
                                      json_each(f.targets_json, '$.syncPipelineIds') t
                        WHERE f.schedule_id = s.id AND f.status = 'open' AND t.value = ?1)
             ORDER BY s.id"
        }
        RunKind::Dbt => {
            "SELECT s.id FROM schedules s
             WHERE (s.deleted_at IS NULL AND s.dbt_project_id = ?1)
                OR EXISTS (
                        SELECT 1 FROM schedule_fires f
                        WHERE f.schedule_id = s.id AND f.status = 'open'
                          AND json_extract(f.targets_json, '$.dbt.projectId') = ?1)
             ORDER BY s.id"
        }
    };
    let ids: Vec<String> = sqlx::query_scalar(sql)
        .bind(target_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    if ids.is_empty() {
        return Ok(());
    }
    Err(conflict("a schedule still uses this process").with_details(json!({ "scheduleIds": ids })))
}

#[derive(Clone, Copy)]
struct NewFire<'a> {
    scheduled_for: &'a str,
    trigger_kind: &'a str,
    triggered_by: &'a str,
    status: &'a str,
}

/// Adds a fire unless this time was already recorded (`EC-1`).
async fn insert_fire(
    tx: &mut Tx<'_>,
    schedule: &Schedule,
    fire: NewFire<'_>,
    now: &str,
) -> Result<Option<String>, ApiError> {
    let targets = serde_json::to_string(&schedule.targets).map_err(json_error)?;
    sqlx::query_scalar(
        "INSERT INTO schedule_fires
             (id, schedule_id, scheduled_for, trigger_kind, triggered_by, status, targets_json,
              created_at, finished_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, CASE ?6 WHEN 'open' THEN NULL ELSE ?8 END)
         ON CONFLICT (schedule_id, scheduled_for) DO NOTHING
         RETURNING id",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&schedule.id)
    .bind(fire.scheduled_for)
    .bind(fire.trigger_kind)
    .bind(fire.triggered_by)
    .bind(fire.status)
    .bind(targets)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db_error)
}

async fn has_open_fire(tx: &mut Tx<'_>, schedule_id: &str) -> Result<bool, ApiError> {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM schedule_fires WHERE schedule_id = ? AND status = 'open')",
    )
    .bind(schedule_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)
}

/// What one attempt of a target ended with.
#[derive(Debug, Clone, sqlx::FromRow)]
struct Attempt {
    target_id: String,
    attempt: i64,
    status: String,
    /// `transient`, `worker_lost`, or another class that is not retried.
    error_class: Option<String>,
    /// Seconds since the run finished.
    age: Option<f64>,
}

#[derive(Debug, PartialEq, Eq)]
enum Step {
    Done,
    Wait,
    Start(i64),
    Failed,
    Cancelled,
}

/// The next step for one target, from its attempts in order (`FR-11`).
fn next_step(attempts: &[&Attempt]) -> Step {
    let Some(last) = attempts.last() else {
        return Step::Start(1);
    };
    match last.status.as_str() {
        "queued" | "running" => return Step::Wait,
        "success" => return Step::Done,
        "cancelled" => return Step::Cancelled,
        _ => {}
    }
    let same_class = attempts
        .iter()
        .filter(|a| a.error_class == last.error_class)
        .count();
    let delay = match (last.error_class.as_deref(), same_class) {
        (Some("transient" | "worker_lost"), 1) => 60.0,
        (Some("transient"), 2) => 300.0,
        _ => return Step::Failed,
    };
    if last.age.is_some_and(|age| age >= delay) {
        Step::Start(last.attempt + 1)
    } else {
        Step::Wait
    }
}

/// An interrupted `dbt` run is classed like a lost sync worker. A run that a
/// user asked to cancel counts as cancelled, also if a restart ended it first.
const DBT_ATTEMPTS: &str = "
    SELECT project_id AS target_id, schedule_attempt AS attempt,
           CASE WHEN status = 'failed' AND cancel_requested THEN 'cancelled' ELSE status END
               AS status,
           CASE WHEN error_summary IN ('WORKER_LOST', 'SERVER_SHUTDOWN') THEN 'worker_lost' END
               AS error_class,
           unixepoch(?2, 'subsec') - unixepoch(finished_at, 'subsec') AS age
    FROM dbt_runs WHERE schedule_fire_id = ?1 ORDER BY schedule_attempt";

const SYNC_ATTEMPTS: &str = "
    SELECT pipeline_id AS target_id, schedule_attempt AS attempt, status, error_class,
           unixepoch(?2, 'subsec') - unixepoch(finished_at, 'subsec') AS age
    FROM sync_runs WHERE schedule_fire_id = ?1 ORDER BY schedule_attempt";

struct OpenFire {
    id: String,
    triggered_by: String,
    targets: ScheduleTargets,
    /// Whether a busy target may no longer delay a run.
    overdue: bool,
}

/// How far one target of a fire is.
enum Progress {
    Done,
    Pending,
    Failed(&'static str),
    Cancelled,
}

/// Starts the next attempt of a target if it is due and the target is free.
async fn advance_target(
    tx: &mut Tx<'_>,
    fire: &OpenFire,
    kind: RunKind,
    target_id: &str,
    now: &str,
) -> Result<Progress, ApiError> {
    let (attempts_sql, busy_sql) = match kind {
        RunKind::Sync => (
            SYNC_ATTEMPTS,
            "SELECT EXISTS(SELECT 1 FROM sync_runs
                           WHERE pipeline_id = ? AND status IN ('queued', 'running'))",
        ),
        RunKind::Dbt => (
            DBT_ATTEMPTS,
            "SELECT EXISTS(SELECT 1 FROM dbt_runs
                           WHERE project_id = ? AND status IN ('queued', 'running'))",
        ),
    };
    let attempts: Vec<Attempt> = sqlx::query_as(attempts_sql)
        .bind(&fire.id)
        .bind(now)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    let own: Vec<&Attempt> = attempts
        .iter()
        .filter(|a| a.target_id == target_id)
        .collect();
    let attempt = match next_step(&own) {
        Step::Done => return Ok(Progress::Done),
        Step::Wait => return Ok(Progress::Pending),
        Step::Failed => return Ok(Progress::Failed("RUN_FAILED")),
        Step::Cancelled => return Ok(Progress::Cancelled),
        Step::Start(attempt) => attempt,
    };

    // The attempts of this fire have ended, so an active run is someone else's.
    let busy: bool = sqlx::query_scalar(busy_sql)
        .bind(target_id)
        .fetch_one(&mut **tx)
        .await
        .map_err(db_error)?;
    if busy {
        return Ok(if fire.overdue {
            Progress::Failed("TARGET_BUSY")
        } else {
            Progress::Pending
        });
    }

    let link = Some((fire.id.as_str(), attempt));
    match (kind, &fire.targets.dbt) {
        (RunKind::Dbt, Some(dbt)) => {
            let project = live_project(&mut **tx, target_id)
                .await?
                .ok_or_else(|| ApiError::new(404, ErrorCode::NotFound, "dbt project not found"))?;
            let run = NewDbtRun {
                id: uuid::Uuid::new_v4().to_string(),
                project_id: project.id,
                command: dbt.command,
                select_expr: dbt.select.clone(),
                exclude_expr: dbt.exclude.clone(),
                full_refresh: false,
                timeout_secs: project.timeout_secs,
                triggered_by: fire.triggered_by.clone(),
                created_at: now.to_string(),
            };
            insert_dbt_run(tx, &run, link).await?;
        }
        _ => {
            insert_sync_run(tx, target_id, &fire.triggered_by, now, link).await?;
        }
    }
    Ok(Progress::Pending)
}

/// `None` while the fire has work left, otherwise its final status and error.
async fn advance_targets(
    tx: &mut Tx<'_>,
    fire: &OpenFire,
    now: &str,
) -> Result<Option<(&'static str, Option<&'static str>)>, ApiError> {
    let mut pending = false;
    let mut error = None;
    for pipeline_id in &fire.targets.sync_pipeline_ids {
        match advance_target(tx, fire, RunKind::Sync, pipeline_id, now).await? {
            Progress::Pending => pending = true,
            Progress::Failed(code) if error != Some("RUN_FAILED") => error = Some(code),
            _ => {}
        }
    }
    if pending {
        return Ok(None);
    }
    if error.is_some() {
        return Ok(Some(("failed", error)));
    }
    let Some(dbt) = &fire.targets.dbt else {
        return Ok(Some(("success", None)));
    };
    Ok(
        match advance_target(tx, fire, RunKind::Dbt, &dbt.project_id, now).await? {
            Progress::Pending => None,
            Progress::Done => Some(("success", None)),
            Progress::Cancelled => Some(("cancelled", None)),
            Progress::Failed(code) => Some(("failed", Some(code))),
        },
    )
}

#[async_trait]
impl ScheduleRepo for SqliteStore {
    async fn create_schedule(&self, schedule: &Schedule, actor_id: &str) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        let dbt = schedule.targets.dbt.as_ref();
        sqlx::query(
            "INSERT INTO schedules
                 (id, name, description, cron, timezone, dbt_project_id, dbt_command, dbt_select,
                  dbt_exclude, paused, alerts_enabled, late_after_minutes, next_fire_at, owner_id,
                  created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&schedule.id)
        .bind(&schedule.name)
        .bind(&schedule.description)
        .bind(&schedule.cron)
        .bind(&schedule.timezone)
        .bind(dbt.map(|d| &d.project_id))
        .bind(dbt.map(|d| d.command.as_str()))
        .bind(dbt.and_then(|d| d.select.as_ref()))
        .bind(dbt.and_then(|d| d.exclude.as_ref()))
        .bind(schedule.paused)
        .bind(schedule.alerts_enabled)
        .bind(schedule.late_after_minutes)
        .bind(&schedule.next_fire_at)
        .bind(&schedule.owner_id)
        .bind(&schedule.created_at)
        .bind(&schedule.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        save_targets(&mut tx, schedule).await?;

        let definition = history::schedule_definition(&mut tx, schedule).await?;
        history::record(
            &mut tx,
            actor_id,
            "schedule.create",
            "schedule",
            &schedule.id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)
    }

    async fn get_schedule(&self, id: &str) -> Result<Option<Schedule>, ApiError> {
        live_schedule(self.pool(), id).await
    }

    async fn list_schedules(&self) -> Result<Vec<Schedule>, ApiError> {
        sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SCHEDULES} ORDER BY s.created_at, s.id"
        )))
        .fetch_all(self.pool())
        .await
        .map_err(db_error)?
        .iter()
        .map(schedule_from_row)
        .collect()
    }

    async fn update_schedule(&self, schedule: &Schedule, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(before) = live_schedule(&mut *tx, &schedule.id).await? else {
            return Ok(false);
        };
        let same_timing = (&before.cron, &before.timezone, before.paused)
            == (&schedule.cron, &schedule.timezone, schedule.paused);
        let next_fire_at = if same_timing {
            &before.next_fire_at
        } else {
            &schedule.next_fire_at
        };
        let dbt = schedule.targets.dbt.as_ref();
        sqlx::query(
            "UPDATE schedules
             SET name = ?, description = ?, cron = ?, timezone = ?, dbt_project_id = ?,
                 dbt_command = ?, dbt_select = ?, dbt_exclude = ?, paused = ?, alerts_enabled = ?,
                 late_after_minutes = ?, next_fire_at = ?, owner_id = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&schedule.name)
        .bind(&schedule.description)
        .bind(&schedule.cron)
        .bind(&schedule.timezone)
        .bind(dbt.map(|d| &d.project_id))
        .bind(dbt.map(|d| d.command.as_str()))
        .bind(dbt.and_then(|d| d.select.as_ref()))
        .bind(dbt.and_then(|d| d.exclude.as_ref()))
        .bind(schedule.paused)
        .bind(schedule.alerts_enabled)
        .bind(schedule.late_after_minutes)
        .bind(next_fire_at)
        .bind(&schedule.owner_id)
        .bind(&schedule.updated_at)
        .bind(&schedule.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        save_targets(&mut tx, schedule).await?;

        let old = history::schedule_definition(&mut tx, &before).await?;
        let new = history::schedule_definition(&mut tx, schedule).await?;
        let changes = history::changes(&old, &new);
        if !changes.is_empty() {
            history::record(
                &mut tx,
                actor_id,
                "schedule.update",
                "schedule",
                &schedule.id,
                json!({ "name": schedule.name, "changes": changes, "passwordChanged": false }),
            )
            .await?;
        }
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn delete_schedule(&self, id: &str, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(schedule) = live_schedule(&mut *tx, id).await? else {
            return Ok(false);
        };
        if has_open_fire(&mut tx, id).await? {
            return Err(conflict(
                "the schedule is running; pause it and delete it when the run has finished",
            ));
        }
        let definition = history::schedule_definition(&mut tx, &schedule).await?;
        history::mark_deleted(&mut tx, "schedules", id).await?;
        history::record(
            &mut tx,
            actor_id,
            "schedule.delete",
            "schedule",
            id,
            history::full(definition),
        )
        .await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn start_manual_fire(
        &self,
        id: &str,
        actor_id: &str,
        now: &str,
    ) -> Result<Option<FireRow>, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(schedule) = live_schedule(&mut *tx, id).await? else {
            return Ok(None);
        };
        let running = || conflict("the schedule is already running");
        if has_open_fire(&mut tx, id).await? {
            return Err(running());
        }
        let fire = NewFire {
            scheduled_for: now,
            trigger_kind: "manual",
            triggered_by: actor_id,
            status: "open",
        };
        let fire_id = insert_fire(&mut tx, &schedule, fire, now)
            .await?
            .ok_or_else(running)?;
        history::record(
            &mut tx,
            actor_id,
            "schedule.run",
            "schedule",
            id,
            json!({ "fireId": fire_id }),
        )
        .await?;
        let this = |query: &mut QueryBuilder<Sqlite>| {
            query.push(" AND f.id = ").push_bind(fire_id);
        };
        let fire = fetch_fires(&mut tx, this, 1).await?.pop();
        tx.commit().await.map_err(db_error)?;
        Ok(fire)
    }

    async fn record_due_fire(
        &self,
        schedule: &Schedule,
        scheduled_for: &str,
        missed: bool,
        next_fire_at: Option<&str>,
        now: &str,
    ) -> Result<Option<String>, ApiError> {
        let mut tx = self.begin_write().await?;
        let Some(current) = live_schedule(&mut *tx, &schedule.id).await? else {
            return Ok(None);
        };
        if !same_clock(&current, schedule) {
            return Ok(None);
        }
        let status = if missed {
            "missed"
        } else if has_open_fire(&mut tx, &schedule.id).await? {
            "skipped_overlap"
        } else {
            "open"
        };
        let fire = NewFire {
            scheduled_for,
            trigger_kind: "cron",
            triggered_by: &current.owner_id,
            status,
        };
        let fire_id = insert_fire(&mut tx, &current, fire, now).await?;
        sqlx::query("UPDATE schedules SET next_fire_at = ? WHERE id = ?")
            .bind(next_fire_at)
            .bind(&schedule.id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(fire_id.filter(|_| status == "open"))
    }

    async fn correct_next_fire(
        &self,
        schedule: &Schedule,
        next_fire_at: &str,
    ) -> Result<(), ApiError> {
        sqlx::query(
            "UPDATE schedules SET next_fire_at = ?
             WHERE id = ? AND deleted_at IS NULL AND NOT paused
               AND next_fire_at IS ? AND cron = ? AND timezone = ?",
        )
        .bind(next_fire_at)
        .bind(&schedule.id)
        .bind(&schedule.next_fire_at)
        .bind(&schedule.cron)
        .bind(&schedule.timezone)
        .execute(self.pool())
        .await
        .map(|_| ())
        .map_err(db_error)
    }

    async fn list_open_fires(&self) -> Result<Vec<String>, ApiError> {
        sqlx::query_scalar(
            "SELECT id FROM schedule_fires WHERE status = 'open' ORDER BY created_at, id",
        )
        .fetch_all(self.pool())
        .await
        .map_err(db_error)
    }

    async fn advance_fire(&self, fire_id: &str, now: &str) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        let row: Option<(String, String, bool)> = sqlx::query_as(
            "SELECT triggered_by, targets_json,
                    unixepoch(?2, 'subsec') - unixepoch(scheduled_for, 'subsec') > ?3
             FROM schedule_fires WHERE id = ?1 AND status = 'open'",
        )
        .bind(fire_id)
        .bind(now)
        .bind(BUSY_LIMIT_SECS)
        .fetch_optional(&mut *tx)
        .await
        .map_err(db_error)?;
        let Some((triggered_by, targets, overdue)) = row else {
            return Ok(());
        };
        let fire = OpenFire {
            id: fire_id.to_string(),
            triggered_by,
            targets: serde_json::from_str(&targets).map_err(json_error)?,
            overdue,
        };
        let end = advance_targets(&mut tx, &fire, now).await?;
        if let Some((status, error_code)) = end {
            sqlx::query(
                "UPDATE schedule_fires SET status = ?, error_code = ?, finished_at = ?
                 WHERE id = ?",
            )
            .bind(status)
            .bind(error_code)
            .bind(now)
            .bind(fire_id)
            .execute(&mut *tx)
            .await
            .map_err(db_error)?;
        }
        let status = end.map_or("open", |(status, _)| status);
        create_alerts(&mut tx, fire_id, status, now).await?;
        tx.commit().await.map_err(db_error)
    }

    async fn latest_fires(&self) -> Result<Vec<FireRow>, ApiError> {
        let mut db = self.pool().acquire().await.map_err(db_error)?;
        let newest = |query: &mut QueryBuilder<Sqlite>| {
            query.push(
                " AND f.id IN (SELECT (SELECT id FROM schedule_fires WHERE schedule_id = o.id
                                       ORDER BY created_at DESC, id DESC LIMIT 1)
                               FROM schedules o WHERE o.deleted_at IS NULL)",
            );
        };
        fetch_fires(&mut db, newest, -1).await
    }
}

/// Whether the timing is still what the scheduler based its decision on.
fn same_clock(a: &Schedule, b: &Schedule) -> bool {
    (&a.cron, &a.timezone, a.paused, &a.next_fire_at)
        == (&b.cron, &b.timezone, b.paused, &b.next_fire_at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ended(attempt: i64, class: &str, age: f64) -> Attempt {
        Attempt {
            target_id: "t".into(),
            attempt,
            status: "failed".into(),
            error_class: Some(class.into()),
            age: Some(age),
        }
    }

    fn step(attempts: &[Attempt]) -> Step {
        next_step(&attempts.iter().collect::<Vec<_>>())
    }

    #[test]
    fn retries_depend_on_the_error_class_and_its_count() {
        assert_eq!(step(&[]), Step::Start(1));
        let first = ended(1, "transient", 59.9);
        assert_eq!(step(std::slice::from_ref(&first)), Step::Wait);
        assert_eq!(step(&[ended(1, "transient", 60.0)]), Step::Start(2));
        assert_eq!(
            step(&[first.clone(), ended(2, "transient", 299.0)]),
            Step::Wait
        );
        assert_eq!(
            step(&[first.clone(), ended(2, "transient", 300.0)]),
            Step::Start(3)
        );
        assert_eq!(
            step(&[
                first.clone(),
                ended(2, "transient", 900.0),
                ended(3, "transient", 900.0)
            ]),
            Step::Failed
        );
        // A lost worker after a transient error still has its own retry.
        assert_eq!(
            step(&[first, ended(2, "worker_lost", 60.0)]),
            Step::Start(3)
        );
        assert_eq!(
            step(&[
                ended(1, "worker_lost", 900.0),
                ended(2, "worker_lost", 900.0)
            ]),
            Step::Failed
        );
        for class in ["authentication", "validation", "schema_drift", "upstream"] {
            assert_eq!(step(&[ended(1, class, 900.0)]), Step::Failed, "{class}");
        }
        // The clock moved back: wait instead of retrying at once.
        assert_eq!(step(&[ended(1, "transient", -500.0)]), Step::Wait);
    }
}
