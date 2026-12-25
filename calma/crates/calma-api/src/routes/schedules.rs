//! Schedules: when to run a set of syncs and then `dbt` (`Spec 03 M1`).

use std::collections::{BTreeSet, HashMap};

use axum::extract::{Path, State};
use axum::http::StatusCode;
use axum::Json;
use calma_dbt::validate_dbt_selector;
use calma_scheduler::{format_time, Timing};
use calma_store::{
    DbtCommand, FireRow, Schedule, ScheduleDbtTarget, ScheduleRepo, ScheduleTargets, UserRole,
};
use jiff::Timestamp;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

use crate::middleware::{not_found, require_role, validation, AuthUser, ValidJson};
use crate::routes::activity::{find_owner, user_refs, validate_docs, FireDto, UserRef};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

const WRITE_ROLES: [UserRole; 2] = [UserRole::Admin, UserRole::Editor];
const MAX_SYNCS: usize = 50;
const MAX_LATE_MINUTES: i64 = 1440;
const PREVIEW_COUNT: usize = 5;

/// Request body of `POST` and `PATCH`. An absent field keeps its value or gets
/// its default.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleInput {
    name: Option<String>,
    description: Option<String>,
    cron: Option<String>,
    timezone: Option<String>,
    sync_pipeline_ids: Option<Vec<String>>,
    /// `Some(None)` is an explicit `null`, which removes the `dbt` target.
    #[serde(default, deserialize_with = "present")]
    dbt: Option<Option<DbtTargetInput>>,
    paused: Option<bool>,
    alerts_enabled: Option<bool>,
    /// `Some(None)` is an explicit `null`, which removes the limit.
    #[serde(default, deserialize_with = "present")]
    late_after_minutes: Option<Option<i64>>,
    owner_id: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DbtTargetInput {
    project_id: String,
    command: DbtCommand,
    select: Option<String>,
    exclude: Option<String>,
}

fn present<'de, D, T>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    D: Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(deserializer).map(Some)
}

#[derive(Debug, Clone, Deserialize)]
pub struct PreviewRequest {
    cron: String,
    timezone: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PreviewDto {
    occurrences: Vec<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScheduleDto {
    id: String,
    name: String,
    description: String,
    cron: String,
    timezone: String,
    sync_pipeline_ids: Vec<String>,
    dbt: Option<ScheduleDbtTarget>,
    paused: bool,
    alerts_enabled: bool,
    late_after_minutes: Option<i64>,
    owner: UserRef,
    next_fire_at: Option<String>,
    last_fire: Option<FireDto>,
    created_at: String,
    updated_at: String,
}

impl ScheduleDto {
    fn new(s: Schedule, owner: UserRef, last_fire: Option<FireDto>) -> Self {
        Self {
            id: s.id,
            name: s.name,
            description: s.description,
            cron: s.cron,
            timezone: s.timezone,
            sync_pipeline_ids: s.targets.sync_pipeline_ids,
            dbt: s.targets.dbt,
            paused: s.paused,
            alerts_enabled: s.alerts_enabled,
            late_after_minutes: s.late_after_minutes,
            owner,
            next_fire_at: s.next_fire_at,
            last_fire,
            created_at: s.created_at,
            updated_at: s.updated_at,
        }
    }
}

async fn to_dtos(state: &AppState, schedules: Vec<Schedule>) -> ApiResult<Vec<ScheduleDto>> {
    let owners = user_refs(
        state,
        schedules.iter().map(|s| s.owner_id.as_str()).collect(),
    )
    .await?;
    let mut fires: HashMap<String, FireRow> = state
        .store()
        .latest_fires()
        .await
        .map_err(ApiFailure::from)?
        .into_iter()
        .map(|fire| (fire.schedule_id.clone(), fire))
        .collect();
    Ok(schedules
        .into_iter()
        .map(|s| {
            let owner = find_owner(&owners, &s.owner_id);
            let last_fire = fires.remove(&s.id).map(FireDto::from);
            ScheduleDto::new(s, owner, last_fire)
        })
        .collect())
}

async fn load(state: &AppState, id: &str) -> ApiResult<Schedule> {
    state
        .store()
        .get_schedule(id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("schedule not found"))
}

async fn load_dto(state: &AppState, id: &str) -> ApiResult<Json<ScheduleDto>> {
    let schedule = load(state, id).await?;
    let mut dtos = to_dtos(state, vec![schedule]).await?;
    Ok(Json(dtos.remove(0)))
}

/// Apply the given fields to a schedule and check the result (`FR-1`, `FR-2`).
async fn apply(
    state: &AppState,
    schedule: &mut Schedule,
    input: ScheduleInput,
    current_owner: &str,
) -> ApiResult<()> {
    if let Some(name) = input.name {
        schedule.name = name.trim().to_string();
    }
    if schedule.name.is_empty() {
        return Err(validation("name must not be empty"));
    }
    if let Some(cron) = input.cron {
        schedule.cron = cron.split_whitespace().collect::<Vec<_>>().join(" ");
    }
    if let Some(timezone) = input.timezone {
        schedule.timezone = timezone.trim().to_string();
    }
    if let Some(ids) = input.sync_pipeline_ids {
        schedule.targets.sync_pipeline_ids = ids;
    }
    let ids = &schedule.targets.sync_pipeline_ids;
    if ids.len() > MAX_SYNCS {
        return Err(validation(format!(
            "syncPipelineIds must not have more than {MAX_SYNCS} entries"
        )));
    }
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(validation("syncPipelineIds must not repeat a pipeline"));
    }
    if let Some(dbt) = input.dbt {
        schedule.targets.dbt = dbt.map(checked_dbt_target).transpose()?;
    }
    if schedule.targets.sync_pipeline_ids.is_empty() && schedule.targets.dbt.is_none() {
        return Err(validation(
            "syncPipelineIds or dbt must name at least one target",
        ));
    }
    if let Some(description) = input.description {
        schedule.description = description;
    }
    if let Some(owner_id) = input.owner_id {
        schedule.owner_id = owner_id;
    }
    validate_docs(
        state,
        &schedule.description,
        &schedule.owner_id,
        current_owner,
    )
    .await?;
    if let Some(paused) = input.paused {
        schedule.paused = paused;
    }
    if let Some(alerts_enabled) = input.alerts_enabled {
        schedule.alerts_enabled = alerts_enabled;
    }
    if let Some(minutes) = input.late_after_minutes {
        if minutes.is_some_and(|m| !(1..=MAX_LATE_MINUTES).contains(&m)) {
            return Err(validation(format!(
                "lateAfterMinutes must be between 1 and {MAX_LATE_MINUTES}"
            )));
        }
        schedule.late_after_minutes = minutes;
    }

    let next = Timing::parse(&schedule.cron, &schedule.timezone)
        .and_then(|timing| timing.upcoming(Timestamp::now(), 1))
        .map_err(ApiFailure::from)?[0];
    schedule.next_fire_at = (!schedule.paused).then(|| format_time(next));
    Ok(())
}

fn checked_dbt_target(dbt: DbtTargetInput) -> ApiResult<ScheduleDbtTarget> {
    if !matches!(
        dbt.command,
        DbtCommand::Run | DbtCommand::Test | DbtCommand::Build
    ) {
        return Err(validation("dbt.command must be one of: run, test, build"));
    }
    let selector = |raw: Option<String>, field: &str| {
        validate_dbt_selector(raw.as_deref(), field)
            .map_err(|err| ApiFailure::from(err.into_api_error()))
    };
    Ok(ScheduleDbtTarget {
        project_id: dbt.project_id,
        command: dbt.command,
        select: selector(dbt.select, "dbt.select")?,
        exclude: selector(dbt.exclude, "dbt.exclude")?,
    })
}

/// `GET /api/v1/schedules`
pub async fn list_schedules(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<ScheduleDto>>> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    let schedules = state
        .store()
        .list_schedules()
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(to_dtos(&state, schedules).await?))
}

/// `POST /api/v1/schedules`
pub async fn create_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    ValidJson(input): ValidJson<ScheduleInput>,
) -> ApiResult<(StatusCode, Json<ScheduleDto>)> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    let now = now_rfc3339();
    let mut schedule = Schedule {
        id: Uuid::new_v4().to_string(),
        name: String::new(),
        description: String::new(),
        cron: String::new(),
        timezone: String::new(),
        targets: ScheduleTargets {
            sync_pipeline_ids: Vec::new(),
            dbt: None,
        },
        paused: false,
        alerts_enabled: true,
        late_after_minutes: None,
        next_fire_at: None,
        owner_id: auth.user.id.clone(),
        created_at: now.clone(),
        updated_at: now,
    };
    apply(&state, &mut schedule, input, &auth.user.id).await?;
    state
        .store()
        .create_schedule(&schedule, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    Ok((StatusCode::CREATED, load_dto(&state, &schedule.id).await?))
}

/// `POST /api/v1/schedules/preview`: the next five occurrences.
pub async fn preview_schedule(
    auth: AuthUser,
    ValidJson(req): ValidJson<PreviewRequest>,
) -> ApiResult<Json<PreviewDto>> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    let occurrences = Timing::parse(&req.cron, &req.timezone)
        .and_then(|timing| timing.upcoming(Timestamp::now(), PREVIEW_COUNT))
        .map_err(ApiFailure::from)?;
    Ok(Json(PreviewDto {
        occurrences: occurrences.into_iter().map(format_time).collect(),
    }))
}

/// `GET /api/v1/schedules/{id}`
pub async fn get_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<ScheduleDto>> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    load_dto(&state, &id).await
}

/// `PATCH /api/v1/schedules/{id}`, also for pause and resume.
pub async fn update_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    ValidJson(input): ValidJson<ScheduleInput>,
) -> ApiResult<Json<ScheduleDto>> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    // Reads the schedule and writes it back, so two changes must not overlap.
    let _guard = state.lock_workspace_write().await;
    let mut schedule = load(&state, &id).await?;
    let current_owner = schedule.owner_id.clone();
    apply(&state, &mut schedule, input, &current_owner).await?;
    schedule.updated_at = now_rfc3339();
    let updated = state
        .store()
        .update_schedule(&schedule, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if !updated {
        return Err(not_found("schedule not found"));
    }
    load_dto(&state, &id).await
}

/// `DELETE /api/v1/schedules/{id}`
pub async fn delete_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    let deleted = state
        .store()
        .delete_schedule(&id, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found("schedule not found"))
    }
}

/// `POST /api/v1/schedules/{id}/run`: start now, also when paused (`FR-7`).
pub async fn run_schedule(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<(StatusCode, Json<FireDto>)> {
    require_role(auth.user.role, &WRITE_ROLES)?;
    let fire = state
        .store()
        .start_manual_fire(&id, &auth.user.id, &now_rfc3339())
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("schedule not found"))?;
    Ok((StatusCode::ACCEPTED, Json(FireDto::from(fire))))
}
