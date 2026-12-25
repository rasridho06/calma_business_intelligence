//! Who is responsible for a process and what happened to it (`Spec 01B`).

use std::collections::HashMap;
use std::str::FromStr;

use axum::extract::{Query, State};
use axum::Json;
use calma_core::{ApiError, ErrorCode};
use calma_store::{
    ActivityRepo, ActivityUser, ChangeFilter, ChangeRow, FireFilter, FireRow, RunFilter, RunKind,
    RunRow, UserRepo, UserRole,
};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::middleware::{require_role, validation, AuthUser};
use crate::state::AppState;
use crate::{ApiFailure, ApiResult};

/// The longest description of a process, in characters (`FR-1`).
const MAX_DESCRIPTION_CHARS: usize = 2_000;

/// A user as shown to other users: never an email address.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UserRef {
    pub id: String,
    pub name: String,
    pub disabled: bool,
}

/// Resolve user IDs to their names, once per user.
pub(crate) async fn user_refs(
    state: &AppState,
    ids: Vec<&str>,
) -> ApiResult<HashMap<String, UserRef>> {
    let mut refs = HashMap::new();
    for id in ids {
        if refs.contains_key(id) {
            continue;
        }
        let user = state
            .store()
            .get_user_by_id(id)
            .await
            .map_err(ApiFailure::from)?;
        if let Some(user) = user {
            refs.insert(
                id.to_string(),
                UserRef {
                    id: user.id,
                    name: user.name,
                    disabled: user.disabled,
                },
            );
        }
    }
    Ok(refs)
}

/// Resolve the owner of one process.
pub(crate) async fn owner_ref(state: &AppState, id: &str) -> ApiResult<UserRef> {
    let refs = user_refs(state, vec![id]).await?;
    Ok(find_owner(&refs, id))
}

/// The owner is a foreign key, so it always resolves; an ID is the fallback.
pub(crate) fn find_owner(refs: &HashMap<String, UserRef>, id: &str) -> UserRef {
    refs.get(id).cloned().unwrap_or_else(|| UserRef {
        id: id.to_string(),
        name: id.to_string(),
        disabled: false,
    })
}

/// Check the description and a new owner of a process (`FR-1`).
///
/// `current_owner` is not checked again, so that a form which sends every field
/// still works after the owner was disabled (`EC-2`).
pub(crate) async fn validate_docs(
    state: &AppState,
    description: &str,
    owner_id: &str,
    current_owner: &str,
) -> ApiResult<()> {
    if description.chars().count() > MAX_DESCRIPTION_CHARS {
        return Err(validation(format!(
            "description must not be longer than {MAX_DESCRIPTION_CHARS} characters"
        )));
    }
    if owner_id == current_owner {
        return Ok(());
    }
    let owner = state
        .store()
        .get_user_by_id(owner_id)
        .await
        .map_err(ApiFailure::from)?;
    match owner {
        Some(user) if !user.disabled && user.role != UserRole::Viewer => Ok(()),
        _ => Err(validation(
            "ownerId must be an enabled user with the admin or editor role",
        )),
    }
}

/// `GET /api/v1/owners`: the users who may own a process (`FR-14`).
///
/// Only an `admin` may list users, so an `editor` gets this short form.
pub async fn list_owners(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<UserRef>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let users = state
        .store()
        .list_users(None, 0)
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(
        users
            .into_iter()
            .filter(|user| !user.disabled && user.role != UserRole::Viewer)
            .map(|user| UserRef {
                id: user.id,
                name: user.name,
                disabled: user.disabled,
            })
            .collect(),
    ))
}

const DEFAULT_PAGE_SIZE: i64 = 50;
const MAX_PAGE_SIZE: i64 = 200;

/// A page of rows, newest first.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Page<T> {
    items: Vec<T>,
    next_cursor: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangesQuery {
    target_type: Option<String>,
    target_id: Option<String>,
    user_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunsQuery {
    kind: Option<String>,
    process_id: Option<String>,
    status: Option<String>,
    user_id: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FiresQuery {
    schedule_id: Option<String>,
    status: Option<String>,
    from: Option<String>,
    to: Option<String>,
    cursor: Option<String>,
    limit: Option<i64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct TargetDto {
    #[serde(rename = "type")]
    target_type: String,
    id: String,
    name: String,
    deleted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangeDto {
    id: String,
    at: String,
    user: Option<UserRef>,
    action: String,
    target: TargetDto,
    changes: Value,
    definition: Value,
    password_changed: bool,
}

#[derive(Debug, Serialize)]
struct ProcessDto {
    id: String,
    name: String,
    deleted: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SyncFiguresDto {
    rows_read: i64,
    rows_written: i64,
    bytes_written: i64,
    cursor_before: Option<String>,
    cursor_after: Option<String>,
    added_columns: Value,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct DbtFiguresDto {
    command: String,
    models_succeeded: i64,
    models_failed: i64,
    tests_passed: i64,
    tests_failed: i64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RunDto {
    id: String,
    kind: &'static str,
    process: ProcessDto,
    run_seq: i64,
    status: String,
    started_by: UserRef,
    created_at: String,
    started_at: Option<String>,
    finished_at: Option<String>,
    error: Option<String>,
    definition: Value,
    sync: Option<SyncFiguresDto>,
    dbt: Option<DbtFiguresDto>,
    schedule: Option<RunScheduleDto>,
}

/// The schedule that started a run (`Spec 03 FR-19`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct RunScheduleDto {
    id: String,
    name: String,
    deleted: bool,
    fire_id: String,
    attempt: i64,
}

/// One time a schedule was due or started by hand (`ScheduleFireDto`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FireDto {
    id: String,
    schedule: ProcessDto,
    scheduled_for: String,
    trigger: String,
    started_by: UserRef,
    status: String,
    error_code: Option<String>,
    runs: Vec<FireRunDto>,
    created_at: String,
    finished_at: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct FireRunDto {
    kind: &'static str,
    run_id: String,
    target_id: String,
    target_name: String,
    attempt: i64,
    status: String,
    error_summary: Option<String>,
}

fn kind_name(kind: RunKind) -> &'static str {
    match kind {
        RunKind::Sync => "sync",
        RunKind::Dbt => "dbt",
    }
}

impl From<FireRow> for FireDto {
    fn from(row: FireRow) -> Self {
        Self {
            id: row.id,
            schedule: ProcessDto {
                id: row.schedule_id,
                name: row.schedule_name,
                deleted: row.schedule_deleted,
            },
            scheduled_for: row.scheduled_for,
            trigger: row.trigger_kind,
            started_by: row.started_by.into(),
            status: row.status,
            error_code: row.error_code,
            runs: row
                .runs
                .into_iter()
                .map(|run| FireRunDto {
                    kind: kind_name(run.kind),
                    run_id: run.id,
                    target_id: run.target_id,
                    target_name: run.target_name,
                    attempt: run.attempt,
                    status: run.status,
                    error_summary: run.error_summary,
                })
                .collect(),
            created_at: row.created_at,
            finished_at: row.finished_at,
        }
    }
}

impl From<ActivityUser> for UserRef {
    fn from(user: ActivityUser) -> Self {
        Self {
            id: user.id,
            name: user.name,
            disabled: user.disabled,
        }
    }
}

/// Parse JSON that this application wrote.
fn stored_json(raw: Option<&str>) -> ApiResult<Value> {
    raw.map_or(Ok(Value::Null), |raw| {
        serde_json::from_str(raw).map_err(|err| {
            ApiFailure::from(ApiError::new(
                500,
                ErrorCode::InternalError,
                format!("the stored history is not valid JSON: {err}"),
            ))
        })
    })
}

impl ChangeDto {
    fn new(row: ChangeRow) -> ApiResult<Self> {
        let mut details = stored_json(row.details_json.as_deref())?;
        // Events from before Spec 01B have neither changes nor a definition.
        let changes = match details["changes"].take() {
            Value::Array(changes) => Value::Array(changes),
            _ => Value::Array(Vec::new()),
        };
        Ok(Self {
            id: row.id,
            at: row.created_at,
            user: row.user.map(UserRef::from),
            action: row.action,
            target: TargetDto {
                target_type: row.target_type,
                id: row.target_id,
                name: row.target_name,
                deleted: row.target_deleted,
            },
            changes,
            password_changed: details["passwordChanged"] == Value::Bool(true),
            definition: details["definition"].take(),
        })
    }
}

impl RunDto {
    fn new(row: RunRow) -> ApiResult<Self> {
        let definition = stored_json(row.definition_json.as_deref())?;
        let (sync, dbt) = match row.kind {
            RunKind::Sync => (
                Some(SyncFiguresDto {
                    rows_read: row.rows_read,
                    rows_written: row.rows_written,
                    bytes_written: row.bytes_written,
                    cursor_before: row.cursor_before,
                    cursor_after: row.cursor_after,
                    added_columns: stored_json(Some(&row.added_columns_json))?,
                }),
                None,
            ),
            RunKind::Dbt => (
                None,
                Some(DbtFiguresDto {
                    command: row.command,
                    models_succeeded: row.models_succeeded,
                    models_failed: row.models_failed,
                    tests_passed: row.tests_passed,
                    tests_failed: row.tests_failed,
                }),
            ),
        };
        Ok(Self {
            id: row.id,
            kind: kind_name(row.kind),
            process: ProcessDto {
                id: row.process_id,
                name: row.process_name,
                deleted: row.process_deleted,
            },
            run_seq: row.run_seq,
            status: row.status,
            started_by: row.started_by.into(),
            created_at: row.created_at,
            started_at: row.started_at,
            finished_at: row.finished_at,
            error: row.error_summary,
            definition,
            sync,
            dbt,
            schedule: row.schedule.map(|s| RunScheduleDto {
                id: s.id,
                name: s.name,
                deleted: s.deleted,
                fire_id: s.fire_id,
                attempt: s.attempt,
            }),
        })
    }
}

/// An empty query parameter means "no filter".
fn given(value: Option<String>) -> Option<String> {
    value.filter(|v| !v.is_empty())
}

fn one_of(value: Option<String>, name: &str, allowed: &[&str]) -> ApiResult<Option<String>> {
    match given(value) {
        Some(v) if !allowed.contains(&v.as_str()) => Err(validation(format!(
            "{name} must be one of: {}",
            allowed.join(", ")
        ))),
        other => Ok(other),
    }
}

/// Bring a time into the stored format, so that it can be compared as text.
fn time(value: Option<String>, name: &str) -> ApiResult<Option<String>> {
    given(value)
        .map(|raw| {
            DateTime::parse_from_rfc3339(&raw)
                .map(|t| {
                    t.with_timezone(&Utc)
                        .to_rfc3339_opts(SecondsFormat::Millis, true)
                })
                .map_err(|_| validation(format!("{name} must be an RFC 3339 time")))
        })
        .transpose()
}

/// Read a cursor, which names the last row of the previous page.
fn cursor<K: FromStr>(value: Option<String>) -> ApiResult<Option<(String, K)>> {
    given(value)
        .map(|raw| {
            raw.split_once('|')
                .and_then(|(at, key)| Some((at.to_string(), key.parse().ok()?)))
                .ok_or_else(|| validation("cursor is not valid"))
        })
        .transpose()
}

fn page_size(limit: Option<i64>) -> usize {
    limit.unwrap_or(DEFAULT_PAGE_SIZE).clamp(1, MAX_PAGE_SIZE) as usize
}

/// Cut the extra row that shows whether another page exists.
fn page<R, T>(
    mut rows: Vec<R>,
    size: usize,
    key: impl Fn(&R) -> String,
    dto: impl Fn(R) -> ApiResult<T>,
) -> ApiResult<Json<Page<T>>> {
    let more = rows.len() > size;
    rows.truncate(size);
    let next_cursor = if more { rows.last().map(key) } else { None };
    let items = rows.into_iter().map(dto).collect::<ApiResult<_>>()?;
    Ok(Json(Page { items, next_cursor }))
}

/// `GET /api/v1/activity/changes` (`FR-11`).
pub async fn list_changes(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ChangesQuery>,
) -> ApiResult<Json<Page<ChangeDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let size = page_size(query.limit);
    let rows = state
        .store()
        .list_changes(&ChangeFilter {
            target_type: one_of(
                query.target_type,
                "targetType",
                &["sync_pipeline", "dbt_project", "schedule", "connector"],
            )?,
            target_id: given(query.target_id),
            user_id: given(query.user_id),
            from: time(query.from, "from")?,
            to: time(query.to, "to")?,
            before: cursor(query.cursor)?,
            limit: size as i64 + 1,
        })
        .await
        .map_err(ApiFailure::from)?;
    page(
        rows,
        size,
        |row| format!("{}|{}", row.created_at, row.seq),
        ChangeDto::new,
    )
}

/// `GET /api/v1/activity/runs` (`FR-11`).
pub async fn list_runs(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<RunsQuery>,
) -> ApiResult<Json<Page<RunDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let size = page_size(query.limit);
    let kind = one_of(query.kind, "kind", &["sync", "dbt"])?.map(|kind| {
        if kind == "sync" {
            RunKind::Sync
        } else {
            RunKind::Dbt
        }
    });
    let rows = state
        .store()
        .list_runs(&RunFilter {
            kind,
            process_id: given(query.process_id),
            status: one_of(
                query.status,
                "status",
                &[
                    "queued",
                    "running",
                    "success",
                    "failed",
                    "cancelled",
                    "paused_schema_drift",
                ],
            )?,
            user_id: given(query.user_id),
            from: time(query.from, "from")?,
            to: time(query.to, "to")?,
            before: cursor(query.cursor)?,
            limit: size as i64 + 1,
        })
        .await
        .map_err(ApiFailure::from)?;
    page(
        rows,
        size,
        |row| format!("{}|{}", row.created_at, row.id),
        RunDto::new,
    )
}

/// `GET /api/v1/activity/fires` (`Spec 03 FR-19`).
pub async fn list_fires(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<FiresQuery>,
) -> ApiResult<Json<Page<FireDto>>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let size = page_size(query.limit);
    let rows = state
        .store()
        .list_fires(&FireFilter {
            schedule_id: given(query.schedule_id),
            status: one_of(
                query.status,
                "status",
                &[
                    "open",
                    "success",
                    "failed",
                    "cancelled",
                    "missed",
                    "skipped_overlap",
                ],
            )?,
            from: time(query.from, "from")?,
            to: time(query.to, "to")?,
            before: cursor(query.cursor)?,
            limit: size as i64 + 1,
        })
        .await
        .map_err(ApiFailure::from)?;
    page(
        rows,
        size,
        |row| format!("{}|{}", row.created_at, row.id),
        |row| Ok(FireDto::from(row)),
    )
}
