//! Alert destinations and deliveries, for `admin` only (`Spec 03 M2`).

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::Json;
use calma_store::{AlertDelivery, AlertDestination, AlertRepo, UserRole};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::json;
use uuid::Uuid;

use crate::middleware::{not_found, require_role, validation, AuthUser, ValidJson};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

const MAX_NAME_CHARS: usize = 200;
const DEFAULT_LIMIT: i64 = 50;
const MAX_LIMIT: i64 = 200;

/// Request body of `POST` and `PATCH`. An absent field keeps its value.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationInput {
    name: Option<String>,
    #[serde(rename = "type")]
    kind: Option<String>,
    url: Option<String>,
    signing_secret: Option<String>,
    enabled: Option<bool>,
}

/// The URL and the secret are never returned (`FR-13`).
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationDto {
    id: String,
    name: String,
    #[serde(rename = "type")]
    kind: String,
    url_host: String,
    enabled: bool,
}

impl From<AlertDestination> for DestinationDto {
    fn from(d: AlertDestination) -> Self {
        Self {
            id: d.id,
            name: d.name,
            kind: d.kind,
            url_host: d.url_host,
            enabled: d.enabled,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DeliveryDto {
    id: String,
    destination_id: String,
    fire_id: String,
    schedule_name: String,
    event: String,
    status: String,
    attempts: i64,
    last_error: Option<String>,
    created_at: String,
}

impl From<AlertDelivery> for DeliveryDto {
    fn from(a: AlertDelivery) -> Self {
        Self {
            id: a.id,
            destination_id: a.destination_id,
            fire_id: a.fire_id,
            schedule_name: a.schedule_name,
            event: a.event,
            status: a.status,
            attempts: a.attempts,
            last_error: a.last_error,
            created_at: a.created_at,
        }
    }
}

#[derive(Debug, Serialize)]
pub struct TestResultDto {
    delivered: bool,
    error: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct DeliveriesQuery {
    limit: Option<i64>,
}

fn apply(state: &AppState, d: &mut AlertDestination, input: DestinationInput) -> ApiResult<()> {
    if let Some(name) = input.name {
        d.name = name.trim().to_string();
    }
    if d.name.is_empty() || d.name.chars().count() > MAX_NAME_CHARS {
        return Err(validation(format!(
            "name must have 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    if let Some(url) = input.url {
        state.alerts().set_url(d, &url).map_err(ApiFailure::from)?;
    }
    if let Some(secret) = input.signing_secret {
        if d.kind == "slack" {
            return Err(validation("signingSecret is only for a webhook"));
        }
        state
            .alerts()
            .set_secret(d, &secret)
            .map_err(ApiFailure::from)?;
    }
    if let Some(enabled) = input.enabled {
        d.enabled = enabled;
    }
    Ok(())
}

async fn load(state: &AppState, id: &str) -> ApiResult<AlertDestination> {
    state
        .store()
        .get_alert_destination(id)
        .await
        .map_err(ApiFailure::from)?
        .ok_or_else(|| not_found("alert destination not found"))
}

/// `GET /api/v1/alert-destinations`
pub async fn list_destinations(
    State(state): State<AppState>,
    auth: AuthUser,
) -> ApiResult<Json<Vec<DestinationDto>>> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    let destinations = state
        .store()
        .list_alert_destinations()
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(destinations.into_iter().map(Into::into).collect()))
}

/// `POST /api/v1/alert-destinations`
pub async fn create_destination(
    State(state): State<AppState>,
    auth: AuthUser,
    ValidJson(input): ValidJson<DestinationInput>,
) -> ApiResult<(StatusCode, Json<DestinationDto>)> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    let kind = match input.kind.as_deref() {
        Some(kind @ ("webhook" | "slack")) => kind.to_string(),
        _ => return Err(validation("type must be one of: webhook, slack")),
    };
    if input.url.is_none() {
        return Err(validation("url is required"));
    }
    if kind == "webhook" && input.signing_secret.is_none() {
        return Err(validation("signingSecret is required for a webhook"));
    }
    let now = now_rfc3339();
    let mut destination = AlertDestination {
        id: Uuid::new_v4().to_string(),
        name: String::new(),
        kind,
        url_ciphertext: Vec::new(),
        url_nonce: Vec::new(),
        secret_ciphertext: None,
        secret_nonce: None,
        url_host: String::new(),
        enabled: true,
        created_at: now.clone(),
        updated_at: now,
    };
    apply(&state, &mut destination, input)?;
    state
        .store()
        .create_alert_destination(&destination, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    Ok((StatusCode::CREATED, Json(destination.into())))
}

/// `PATCH /api/v1/alert-destinations/{id}`
pub async fn update_destination(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
    ValidJson(input): ValidJson<DestinationInput>,
) -> ApiResult<Json<DestinationDto>> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    // Reads the destination and writes it back, so two changes must not overlap.
    let _guard = state.lock_workspace_write().await;
    let mut destination = load(&state, &id).await?;
    if input
        .kind
        .as_ref()
        .is_some_and(|kind| *kind != destination.kind)
    {
        return Err(validation("type cannot change"));
    }
    apply(&state, &mut destination, input)?;
    destination.updated_at = now_rfc3339();
    let updated = state
        .store()
        .update_alert_destination(&destination, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if !updated {
        return Err(not_found("alert destination not found"));
    }
    Ok(Json(destination.into()))
}

/// `DELETE /api/v1/alert-destinations/{id}`, with its deliveries.
pub async fn delete_destination(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<StatusCode> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    let deleted = state
        .store()
        .delete_alert_destination(&id, &auth.user.id)
        .await
        .map_err(ApiFailure::from)?;
    if deleted {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(not_found("alert destination not found"))
    }
}

/// `POST /api/v1/alert-destinations/{id}/test`: one attempt, at once.
pub async fn test_destination(
    State(state): State<AppState>,
    auth: AuthUser,
    Path(id): Path<String>,
) -> ApiResult<Json<TestResultDto>> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    let destination = load(&state, &id).await?;
    let body = if destination.kind == "slack" {
        json!({ "text": "Test message from Calma. Alerts will arrive here." })
    } else {
        json!({ "type": "test", "timestamp": now_rfc3339(), "data": {} })
    };
    let sent = state
        .alerts()
        .send(
            &destination,
            &Uuid::new_v4().to_string(),
            &body.to_string(),
            Timestamp::now(),
        )
        .await;
    Ok(Json(TestResultDto {
        delivered: sent.is_ok(),
        error: sent.err().map(|err| err.message),
    }))
}

/// `GET /api/v1/alert-deliveries?limit=50`, newest first.
pub async fn list_deliveries(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<DeliveriesQuery>,
) -> ApiResult<Json<Vec<DeliveryDto>>> {
    require_role(auth.user.role, &[UserRole::Admin])?;
    let limit = query.limit.unwrap_or(DEFAULT_LIMIT);
    if !(1..=MAX_LIMIT).contains(&limit) {
        return Err(validation(format!(
            "limit must be between 1 and {MAX_LIMIT}"
        )));
    }
    let deliveries = state
        .store()
        .list_alert_deliveries(limit)
        .await
        .map_err(ApiFailure::from)?;
    Ok(Json(deliveries.into_iter().map(Into::into).collect()))
}
