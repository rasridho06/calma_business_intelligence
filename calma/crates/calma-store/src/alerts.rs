//! Alert destinations and deliveries (`Spec 03 FR-13`–`FR-16`).

use async_trait::async_trait;
use calma_core::{ApiError, ErrorCode};
use serde_json::json;
use sqlx::Sqlite;

use crate::activity::fetch_fires;
use crate::history::{self, Tx};
use crate::models::{AlertDelivery, AlertDestination, AlertResult, DueAlert, FireRow, FireRunRow};
use crate::sqlite::{db_error, SqliteStore};
use crate::traits::AlertRepo;

/// `FR-13`.
const MAX_DESTINATIONS: i64 = 10;
/// `FR-16`.
pub const MAX_ALERT_ATTEMPTS: i64 = 6;
/// Longer than one attempt can take, so that no other process repeats it.
const LEASE: &str = "+60 seconds";
/// Alerts for one loop. The rest follows two seconds later.
const BATCH: i64 = 20;
/// Failed runs that a Slack message lists.
const MAX_SLACK_RUNS: usize = 10;

/// What the alert rules need to know about a fire.
#[derive(sqlx::FromRow)]
struct FireState {
    schedule_id: String,
    late_after_minutes: Option<i64>,
    open_secs: f64,
    previous: Option<String>,
}

/// Creates the alerts of a fire in the transaction that changed it (`FR-14`,
/// `FR-15`). `status` is the new status, or `open`.
pub(crate) async fn create_alerts(
    tx: &mut Tx<'_>,
    fire_id: &str,
    status: &str,
    now: &str,
) -> Result<(), ApiError> {
    if !matches!(status, "open" | "failed" | "success") {
        return Ok(());
    }
    let state: Option<FireState> = sqlx::query_as(
        "SELECT f.schedule_id, s.late_after_minutes,
                unixepoch(?2, 'subsec') - unixepoch(f.created_at, 'subsec') AS open_secs,
                (SELECT p.status FROM schedule_fires p
                 WHERE p.schedule_id = f.schedule_id AND p.id <> f.id
                   AND p.status IN ('success', 'failed')
                 ORDER BY p.created_at DESC, p.id DESC LIMIT 1) AS previous
         FROM schedule_fires f JOIN schedules s ON s.id = f.schedule_id
         WHERE f.id = ?1 AND s.alerts_enabled",
    )
    .bind(fire_id)
    .bind(now)
    .fetch_optional(&mut **tx)
    .await
    .map_err(db_error)?;
    let Some(state) = state else {
        return Ok(());
    };
    let was_failing = state.previous.as_deref() == Some("failed");
    let late = state
        .late_after_minutes
        .is_some_and(|minutes| state.open_secs > minutes as f64 * 60.0);
    let (event, destinations) = match status {
        "failed" if was_failing => ("still_failing", REMIND),
        "failed" => ("failed", EVERY),
        "success" if was_failing => ("recovered", EVERY),
        "open" if late => ("late", FIRST_LATE),
        _ => return Ok(()),
    };
    let destinations: Vec<(String, String)> = sqlx::query_as(destinations)
        .bind(fire_id)
        .bind(&state.schedule_id)
        .fetch_all(&mut **tx)
        .await
        .map_err(db_error)?;
    if destinations.is_empty() {
        return Ok(());
    }

    let this = |query: &mut sqlx::QueryBuilder<Sqlite>| {
        query.push(" AND f.id = ").push_bind(fire_id.to_string());
    };
    let Some(fire) = fetch_fires(tx, this, 1).await?.pop() else {
        return Ok(());
    };
    for (destination_id, kind) in destinations {
        let body = if kind == "slack" {
            slack_body(event, &fire)
        } else {
            webhook_body(event, &fire, now)
        };
        sqlx::query(REPLACE)
            .bind(&destination_id)
            .bind(&state.schedule_id)
            .bind(event)
            .bind(now)
            .execute(&mut **tx)
            .await
            .map_err(db_error)?;
        sqlx::query(
            "INSERT INTO alert_deliveries
                 (id, fire_id, destination_id, event, payload_json, next_attempt_at, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?6)
             ON CONFLICT (fire_id, destination_id, event) DO NOTHING",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(fire_id)
        .bind(destination_id)
        .bind(event)
        .bind(body.to_string())
        .bind(now)
        .execute(&mut **tx)
        .await
        .map_err(db_error)?;
    }
    Ok(())
}

const EVERY: &str = "SELECT id, type FROM alert_destinations WHERE enabled";

/// Destinations without an alert for the failed fires of the last 23 hours. The
/// planned times count, so a daily schedule is reported every day, whatever its
/// runs take and also when clocks change. A destination that was added while the
/// schedule already failed gets its first alert here.
const REMIND: &str = "
    SELECT d.id, d.type FROM alert_destinations d
    WHERE d.enabled AND NOT EXISTS (
        SELECT 1 FROM alert_deliveries a JOIN schedule_fires f ON f.id = a.fire_id
        WHERE a.destination_id = d.id AND a.event IN ('failed', 'still_failing')
          AND f.schedule_id = ?2
          AND unixepoch(f.scheduled_for) >
              (SELECT unixepoch(scheduled_for, '-23 hours') FROM schedule_fires WHERE id = ?1))";

/// Ends alerts that wait for another attempt and are no longer true (`FR-16`).
/// `late` replaces only `late`: it does not tell how the fire before it ended.
const REPLACE: &str = "
    UPDATE alert_deliveries
    SET status = 'failed', finished_at = ?4, last_error = 'replaced by a newer alert'
    WHERE status = 'pending' AND destination_id = ?1 AND (?3 <> 'late' OR event = 'late')
      AND fire_id IN (SELECT id FROM schedule_fires WHERE schedule_id = ?2)";

const FIRST_LATE: &str = "
    SELECT id, type FROM alert_destinations
    WHERE enabled AND NOT EXISTS (
        SELECT 1 FROM alert_deliveries WHERE fire_id = ?1 AND event = 'late')";

/// The last attempt of every target that did not succeed.
fn failed_runs(fire: &FireRow) -> Vec<&FireRunRow> {
    fire.runs
        .iter()
        .filter(|run| {
            matches!(run.status.as_str(), "failed" | "paused_schema_drift")
                && !fire.runs.iter().any(|other| {
                    other.kind == run.kind
                        && other.target_id == run.target_id
                        && other.attempt > run.attempt
                })
        })
        .collect()
}

/// The kind of error in fixed words. The stored text can quote row data and SQL,
/// so it stays in Activity (`NFR-3`).
fn error_kind(run: &FireRunRow) -> &'static str {
    let summary = run.error_summary.as_deref().unwrap_or_default();
    match summary.split(':').next().unwrap_or_default() {
        "WORKER_LOST" => return "the worker stopped",
        "SERVER_SHUTDOWN" => return "Calma was stopped",
        "DBT_RUN_TIMEOUT" => return "dbt took too long",
        "DBT_RUNTIME_UNAVAILABLE" => return "dbt is not available",
        _ => {}
    }
    match run.error_class.as_deref() {
        Some("transient") => "the connection was lost or timed out",
        Some("authentication") => "the login was rejected",
        Some("validation") => "a setting is not valid",
        Some("schema_drift") => "the source columns changed",
        Some("upstream") => "the database reported an error",
        Some("store") => "Calma could not save its own data",
        _ => "the run failed",
    }
}

fn webhook_body(event: &str, fire: &FireRow, now: &str) -> serde_json::Value {
    let runs: Vec<_> = failed_runs(fire)
        .into_iter()
        .map(|run| {
            json!({
                "kind": run.kind.as_str(),
                "runId": run.id,
                "targetName": run.target_name,
                "error": error_kind(run),
            })
        })
        .collect();
    json!({
        "type": format!("schedule.{event}"),
        "timestamp": now,
        "data": {
            "scheduleId": fire.schedule_id,
            "scheduleName": fire.schedule_name,
            "fireId": fire.id,
            "scheduledFor": fire.scheduled_for,
            "status": fire.status,
            "errorCode": fire.error_code,
            "failedRuns": runs,
        },
    })
}

fn slack_body(event: &str, fire: &FireRow) -> serde_json::Value {
    let what = match event {
        "failed" => "failed",
        "still_failing" => "is still failing",
        "recovered" => "works again",
        _ => "is late: it is still running",
    };
    let mut text = format!(
        "Calma schedule \"{}\" {what} (due {}).",
        fire.schedule_name, fire.scheduled_for
    );
    if fire.error_code.as_deref() == Some("TARGET_BUSY") {
        text.push_str("\nAnother run kept a pipeline or project busy for 24 hours.");
    }
    let runs = failed_runs(fire);
    for run in runs.iter().take(MAX_SLACK_RUNS) {
        text.push_str(&format!(
            "\n• {} {}: {} (run {})",
            run.kind.as_str(),
            run.target_name,
            error_kind(run),
            run.id
        ));
    }
    if runs.len() > MAX_SLACK_RUNS {
        text.push_str(&format!("\n… and {} more", runs.len() - MAX_SLACK_RUNS));
    }
    // Slack reads `<...>` as links and mentions such as `<!channel>`.
    let text = text
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;");
    json!({ "text": text })
}

async fn record(
    tx: &mut Tx<'_>,
    actor_id: &str,
    action: &str,
    d: &AlertDestination,
) -> Result<(), ApiError> {
    let details = json!({ "name": d.name, "host": d.url_host });
    history::record(tx, actor_id, action, "alert_destination", &d.id, details).await
}

#[async_trait]
impl AlertRepo for SqliteStore {
    async fn list_alert_destinations(&self) -> Result<Vec<AlertDestination>, ApiError> {
        sqlx::query_as("SELECT * FROM alert_destinations ORDER BY name")
            .fetch_all(self.pool())
            .await
            .map_err(db_error)
    }

    async fn get_alert_destination(&self, id: &str) -> Result<Option<AlertDestination>, ApiError> {
        sqlx::query_as("SELECT * FROM alert_destinations WHERE id = ?")
            .bind(id)
            .fetch_optional(self.pool())
            .await
            .map_err(db_error)
    }

    async fn create_alert_destination(
        &self,
        d: &AlertDestination,
        actor_id: &str,
    ) -> Result<(), ApiError> {
        let mut tx = self.begin_write().await?;
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM alert_destinations")
            .fetch_one(&mut *tx)
            .await
            .map_err(db_error)?;
        if count >= MAX_DESTINATIONS {
            return Err(ApiError::new(
                409,
                ErrorCode::Conflict,
                format!("at most {MAX_DESTINATIONS} alert destinations are possible"),
            ));
        }
        sqlx::query(
            "INSERT INTO alert_destinations
                 (id, name, type, url_ciphertext, url_nonce, secret_ciphertext, secret_nonce,
                  url_host, enabled, created_at, updated_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&d.id)
        .bind(&d.name)
        .bind(&d.kind)
        .bind(&d.url_ciphertext)
        .bind(&d.url_nonce)
        .bind(&d.secret_ciphertext)
        .bind(&d.secret_nonce)
        .bind(&d.url_host)
        .bind(d.enabled)
        .bind(&d.created_at)
        .bind(&d.updated_at)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        record(&mut tx, actor_id, "alert_destination.create", d).await?;
        tx.commit().await.map_err(db_error)
    }

    async fn update_alert_destination(
        &self,
        d: &AlertDestination,
        actor_id: &str,
    ) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let updated = sqlx::query(
            "UPDATE alert_destinations
             SET name = ?, url_ciphertext = ?, url_nonce = ?, secret_ciphertext = ?,
                 secret_nonce = ?, url_host = ?, enabled = ?, updated_at = ?
             WHERE id = ?",
        )
        .bind(&d.name)
        .bind(&d.url_ciphertext)
        .bind(&d.url_nonce)
        .bind(&d.secret_ciphertext)
        .bind(&d.secret_nonce)
        .bind(&d.url_host)
        .bind(d.enabled)
        .bind(&d.updated_at)
        .bind(&d.id)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        if updated.rows_affected() == 0 {
            return Ok(false);
        }
        record(&mut tx, actor_id, "alert_destination.update", d).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn delete_alert_destination(&self, id: &str, actor_id: &str) -> Result<bool, ApiError> {
        let mut tx = self.begin_write().await?;
        let deleted: Option<AlertDestination> =
            sqlx::query_as("DELETE FROM alert_destinations WHERE id = ? RETURNING *")
                .bind(id)
                .fetch_optional(&mut *tx)
                .await
                .map_err(db_error)?;
        let Some(deleted) = deleted else {
            return Ok(false);
        };
        record(&mut tx, actor_id, "alert_destination.delete", &deleted).await?;
        tx.commit().await.map_err(db_error)?;
        Ok(true)
    }

    async fn list_alert_deliveries(&self, limit: i64) -> Result<Vec<AlertDelivery>, ApiError> {
        sqlx::query_as(
            "SELECT a.id, a.destination_id, a.fire_id, a.event, a.status, a.attempts,
                    a.last_error, a.created_at, d.name AS destination_name,
                    COALESCE(s.deleted_name, s.name) AS schedule_name
             FROM alert_deliveries a
             JOIN alert_destinations d ON d.id = a.destination_id
             JOIN schedule_fires f ON f.id = a.fire_id
             JOIN schedules s ON s.id = f.schedule_id
             ORDER BY a.created_at DESC, a.id DESC LIMIT ?",
        )
        .bind(limit)
        .fetch_all(self.pool())
        .await
        .map_err(db_error)
    }

    async fn claim_due_alerts(&self, now: &str) -> Result<Vec<DueAlert>, ApiError> {
        // Most loops find nothing: do not take the write lock for that.
        let any: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM alert_deliveries
                           WHERE status = 'pending' AND next_attempt_at <= ?)",
        )
        .bind(now)
        .fetch_one(self.pool())
        .await
        .map_err(db_error)?;
        if !any {
            return Ok(Vec::new());
        }

        let mut tx = self.begin_write().await?;
        // The process stopped during the last attempt, or nobody wants the alert.
        sqlx::query(
            "UPDATE alert_deliveries
             SET status = 'failed', finished_at = ?1,
                 last_error = CASE WHEN attempts >= ?2 THEN COALESCE(last_error, 'interrupted')
                                   ELSE 'the destination is disabled' END
             WHERE status = 'pending' AND next_attempt_at <= ?1
               AND (attempts >= ?2 OR destination_id IN
                        (SELECT id FROM alert_destinations WHERE NOT enabled))",
        )
        .bind(now)
        .bind(MAX_ALERT_ATTEMPTS)
        .execute(&mut *tx)
        .await
        .map_err(db_error)?;
        let claimed: Vec<(String, String, String, i64)> = sqlx::query_as(
            "UPDATE alert_deliveries
             SET attempts = attempts + 1,
                 next_attempt_at = strftime('%Y-%m-%dT%H:%M:%fZ', ?1, ?2)
             WHERE id IN (SELECT id FROM alert_deliveries
                          WHERE status = 'pending' AND next_attempt_at <= ?1
                          ORDER BY next_attempt_at, id LIMIT ?3)
             RETURNING id, destination_id, payload_json, attempts",
        )
        .bind(now)
        .bind(LEASE)
        .bind(BATCH)
        .fetch_all(&mut *tx)
        .await
        .map_err(db_error)?;
        let destinations: Vec<AlertDestination> =
            sqlx::query_as("SELECT * FROM alert_destinations")
                .fetch_all(&mut *tx)
                .await
                .map_err(db_error)?;
        tx.commit().await.map_err(db_error)?;
        Ok(claimed
            .into_iter()
            .filter_map(|(id, destination_id, payload_json, attempt)| {
                let destination = destinations.iter().find(|d| d.id == destination_id)?;
                Some(DueAlert {
                    id,
                    payload_json,
                    attempt,
                    destination: destination.clone(),
                })
            })
            .collect())
    }

    async fn finish_alert_attempt(
        &self,
        id: &str,
        attempt: i64,
        result: &AlertResult,
        now: &str,
    ) -> Result<(), ApiError> {
        let (status, error, next) = match result {
            AlertResult::Sent => ("sent", None, None),
            AlertResult::Retry { error, at } => ("pending", Some(error), Some(at)),
            AlertResult::Failed { error } => ("failed", Some(error), None),
        };
        // The attempt number protects a newer attempt of another process. An alert
        // that was replaced while it was on its way still counts as sent.
        sqlx::query(
            "UPDATE alert_deliveries
             SET status = ?1, last_error = ?2, next_attempt_at = COALESCE(?3, next_attempt_at),
                 finished_at = CASE ?1 WHEN 'pending' THEN NULL ELSE ?4 END
             WHERE id = ?5 AND (status = 'pending' OR ?1 = 'sent') AND attempts = ?6",
        )
        .bind(status)
        .bind(error)
        .bind(next)
        .bind(now)
        .bind(id)
        .bind(attempt)
        .execute(self.pool())
        .await
        .map(|_| ())
        .map_err(db_error)
    }

    async fn delete_old_alerts(&self, now: &str) -> Result<(), ApiError> {
        const OLD: &str = "finished_at < strftime('%Y-%m-%dT%H:%M:%fZ', ?, '-90 days')";
        let any: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT EXISTS(SELECT 1 FROM alert_deliveries WHERE {OLD})"
        )))
        .bind(now)
        .fetch_one(self.pool())
        .await
        .map_err(db_error)?;
        if any {
            sqlx::query(sqlx::AssertSqlSafe(format!(
                "DELETE FROM alert_deliveries WHERE {OLD}"
            )))
            .bind(now)
            .execute(self.pool())
            .await
            .map_err(db_error)?;
        }
        Ok(())
    }
}
