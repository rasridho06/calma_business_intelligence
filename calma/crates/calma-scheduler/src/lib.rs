//! The Calma scheduler (`Spec 03`).
//!
//! It only decides **when** a run is added to the sync and `dbt` queues. The
//! existing workers execute the runs, and the store keeps every step in one
//! transaction, so several schedulers can share one database file.

mod alerts;
mod timing;

use std::sync::Arc;
use std::time::Duration;

use calma_core::ApiError;
use calma_store::{Schedule, ScheduleRepo};
use jiff::Timestamp;
use tokio::sync::watch;

pub use alerts::{AlertSender, AlertWorker, SendError};
pub use timing::{format_time, Timing};

/// `FR-5` asks for at most 5 seconds.
const POLL_INTERVAL: Duration = Duration::from_secs(2);

/// An older missed time is recorded but not run (`FR-6`).
const MAX_CATCH_UP_SECS: i64 = 24 * 3600;

/// Starts due schedules and follows their open fires.
pub struct Scheduler<S> {
    store: Arc<S>,
}

impl<S: ScheduleRepo + Send + Sync + 'static> Scheduler<S> {
    pub fn new(store: Arc<S>) -> Self {
        Self { store }
    }

    /// Runs until `shutdown` becomes `true`. Errors are logged and tried again
    /// on the next loop (`EC-3`).
    pub async fn run(self, mut shutdown: watch::Receiver<bool>) {
        tracing::info!("scheduler loop started");
        while !*shutdown.borrow() {
            self.tick(Timestamp::now()).await;
            tokio::select! {
                biased;
                changed = shutdown.changed() => if changed.is_err() { break },
                _ = tokio::time::sleep(POLL_INTERVAL) => {}
            }
        }
        tracing::info!("scheduler loop stopped");
    }

    /// One loop. `now` is a parameter so that tests control the time (`NFR-4`).
    pub async fn tick(&self, now: Timestamp) {
        // Open fires first: one whose last run just ended must not make the
        // next fire of its schedule an overlap.
        match self.store.list_open_fires().await {
            Ok(fires) => {
                for fire_id in fires {
                    self.advance(&fire_id, now).await;
                }
            }
            Err(err) => tracing::warn!(error = %err, "failed to read the open schedule runs"),
        }
        let schedules = match self.store.list_schedules().await {
            Ok(schedules) => schedules,
            Err(err) => {
                tracing::warn!(error = %err, "failed to read the schedules");
                return;
            }
        };
        for schedule in schedules.iter().filter(|s| !s.paused) {
            match self.fire_if_due(schedule, now).await {
                Ok(Some(fire_id)) => self.advance(&fire_id, now).await,
                Ok(None) => {}
                Err(err) => {
                    tracing::warn!(schedule_id = %schedule.id, error = %err, "failed to check a schedule");
                }
            }
        }
    }

    async fn advance(&self, fire_id: &str, now: Timestamp) {
        if let Err(err) = self.store.advance_fire(fire_id, &format_time(now)).await {
            tracing::warn!(fire_id = %fire_id, error = %err, "failed to continue a schedule run");
        }
    }

    /// Returns the fire that this call opened.
    async fn fire_if_due(
        &self,
        schedule: &Schedule,
        now: Timestamp,
    ) -> Result<Option<String>, ApiError> {
        let timing = Timing::parse(&schedule.cron, &schedule.timezone)?;
        let next = timing.next_after(now);
        let planned = schedule
            .next_fire_at
            .as_deref()
            .and_then(|at| at.parse::<Timestamp>().ok());
        match (planned, next) {
            (Some(planned), _) if planned <= now => {
                // Only the newest missed time runs (`FR-6`).
                let due = timing.last_until(now).map_or(planned, |t| t.max(planned));
                let missed = now.as_second() - due.as_second() > MAX_CATCH_UP_SECS;
                self.store
                    .record_due_fire(
                        schedule,
                        &format_time(due),
                        missed,
                        next.map(format_time).as_deref(),
                        &format_time(now),
                    )
                    .await
            }
            // The clock was ahead when this time was planned (`EC-2`).
            (Some(planned), Some(next)) if planned > next => {
                self.store
                    .correct_next_fire(schedule, &format_time(next))
                    .await?;
                Ok(None)
            }
            _ => Ok(None),
        }
    }
}
