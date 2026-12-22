//! Warehouse-backed Data Contract verification endpoints (`Spec 02 FR-13`, `AC-11`, `EC-9`, `EC-11`).

use axum::extract::{Query, State};
use axum::Json;
use calma_bi::DatasetDef;
use calma_connector::{decrypt_secret, EngineContext, EngineRegistry, SqlDialect};
use calma_core::{ApiError, ErrorCode};
use calma_dbt::{evaluate_dbt_model_contract, evaluate_sql_contract};
use calma_store::{
    AssetKind, ConnectorRepo, ContractCheckRunRecord, ContractRepo, ContractTargetType,
    ContractViolationRecord, DbtRepo, UserRole, WorkspaceRepo,
};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::middleware::{require_role, validation, AuthUser, ValidJson};
use crate::state::{now_rfc3339, AppState};
use crate::{ApiFailure, ApiResult};

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RunContractCheckRequest {
    pub target_type: ContractTargetType,
    pub target_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ListContractChecksQuery {
    pub target_type: ContractTargetType,
    pub target_id: String,
    pub limit: Option<i64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContractCheckRunDto {
    pub id: String,
    pub target_type: String,
    pub target_id: String,
    pub passed: bool,
    pub row_count_checked: i64,
    pub violations: Vec<ContractViolationRecord>,
    pub elapsed_ms: i64,
    pub checked_by: String,
    pub checked_at: String,
}

impl From<ContractCheckRunRecord> for ContractCheckRunDto {
    fn from(r: ContractCheckRunRecord) -> Self {
        Self {
            id: r.id,
            target_type: r.target_type.as_str().to_string(),
            target_id: r.target_id,
            passed: r.passed,
            row_count_checked: r.row_count_checked,
            violations: r.violations,
            elapsed_ms: r.elapsed_ms,
            checked_by: r.checked_by,
            checked_at: r.checked_at,
        }
    }
}

/// `POST /api/v1/contracts/check`
pub async fn run_contract_check(
    State(state): State<AppState>,
    auth: AuthUser,
    body: ValidJson<RunContractCheckRequest>,
) -> ApiResult<Json<ContractCheckRunDto>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;

    let req = body.0;
    let target_id = req.target_id.trim().to_string();
    if target_id.is_empty() {
        return Err(validation("targetId must not be empty"));
    }

    let registry = EngineRegistry::with_default_engines();
    let caps = state.config().query_caps;
    let is_admin = auth.user.role == UserRole::Admin;

    let (commit_id, dbt_run_id, passed, row_count_checked, violations, elapsed_ms) = match req
        .target_type
    {
        ContractTargetType::Dataset => {
            let row = state
                .store()
                .get_head_asset(AssetKind::Dataset, &target_id)
                .await
                .map_err(ApiFailure::from)?
                .ok_or_else(|| {
                    ApiFailure::from(ApiError::new(404, ErrorCode::NotFound, "dataset not found"))
                })?;
            let ds: DatasetDef = serde_json::from_str(&row.definition_json).map_err(|e| {
                ApiFailure::from(ApiError::new(
                    500,
                    ErrorCode::InternalError,
                    format!("corrupt dataset definition: {e}"),
                ))
            })?;
            let contract = ds
                .contract
                .ok_or_else(|| validation("dataset does not define a contract to verify"))?;

            let connector = state
                .store()
                .get_connector(&ds.connector_id)
                .await
                .map_err(ApiFailure::from)?
                .ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        "backing connector not found",
                    ))
                })?;
            let dialect = SqlDialect::from_connector_type(&connector.connector_type)
                .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
            let engine = registry
                .engine_for(&connector.connector_type)
                .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            let secret = decrypt_secret(state.cipher(), &connector)
                .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            let tables = state
                .store()
                .list_discovered_tables(&connector.id)
                .await
                .map_err(ApiFailure::from)?;
            let ctx =
                EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
                    .with_tables(&tables);

            let (passed, rows, violations, elapsed) = evaluate_sql_contract(
                engine.as_ref(),
                &ctx,
                dialect,
                &ds.sql,
                &contract,
                &caps,
                is_admin,
            )
            .await
            .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            (
                Some(row.head_commit_id),
                None,
                passed,
                rows,
                violations,
                elapsed,
            )
        }
        ContractTargetType::DbtModel => {
            let (project_id, unique_id) = target_id.split_once(':').ok_or_else(|| {
                validation("dbt_model targetId must be formatted as '<projectId>:<uniqueId>'")
            })?;
            let project = state
                .store()
                .get_dbt_project(project_id)
                .await
                .map_err(ApiFailure::from)?
                .ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        "dbt project not found",
                    ))
                })?;
            let (node, columns) = state
                .store()
                .get_dbt_node(project_id, unique_id)
                .await
                .map_err(ApiFailure::from)?
                .ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        "dbt model not found",
                    ))
                })?;
            let connector = state
                .store()
                .get_connector(&project.target_connector_id)
                .await
                .map_err(ApiFailure::from)?
                .ok_or_else(|| {
                    ApiFailure::from(ApiError::new(
                        404,
                        ErrorCode::NotFound,
                        "target connector not found",
                    ))
                })?;
            let dialect = SqlDialect::from_connector_type(&connector.connector_type)
                .map_err(|e| ApiFailure::from(e.into_engine_error().into_api_error()))?;
            let engine = registry
                .engine_for(&connector.connector_type)
                .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            let secret = decrypt_secret(state.cipher(), &connector)
                .map_err(|e| ApiFailure::from(e.into_api_error()))?;
            let tables = state
                .store()
                .list_discovered_tables(&connector.id)
                .await
                .map_err(ApiFailure::from)?;
            let ctx =
                EngineContext::new(&connector, secret, state.config().host_allowlist.as_ref())
                    .with_tables(&tables);

            let (passed, rows, violations, elapsed) = evaluate_dbt_model_contract(
                engine.as_ref(),
                &ctx,
                dialect,
                &node,
                &columns,
                &caps,
                is_admin,
            )
            .await
            .map_err(|e| ApiFailure::from(e.into_api_error()))?;

            let latest_run_id = state
                .store()
                .list_dbt_runs(project_id, 1)
                .await
                .map_err(ApiFailure::from)?
                .first()
                .map(|r| r.id.clone());

            (None, latest_run_id, passed, rows, violations, elapsed)
        }
    };

    let record = ContractCheckRunRecord {
        id: Uuid::new_v4().to_string(),
        target_type: req.target_type,
        target_id: target_id.clone(),
        commit_id,
        dbt_run_id,
        passed,
        row_count_checked,
        violations,
        elapsed_ms: elapsed_ms as i64,
        checked_by: auth.user.id.clone(),
        checked_at: now_rfc3339(),
    };

    state
        .store()
        .insert_contract_check_run(&record)
        .await
        .map_err(ApiFailure::from)?;

    crate::routes::auth::insert_audit(
        &state,
        Some(&auth.user.id),
        "contract.check",
        req.target_type.as_str(),
        Some(&target_id),
        Some(serde_json::json!({
            "checkId": record.id,
            "passed": record.passed,
            "violationCount": record.violations.len(),
        })),
    )
    .await?;

    Ok(Json(ContractCheckRunDto::from(record)))
}

/// `GET /api/v1/contracts/checks?targetType=...&targetId=...&limit=20`
pub async fn list_contract_checks(
    State(state): State<AppState>,
    auth: AuthUser,
    Query(query): Query<ListContractChecksQuery>,
) -> ApiResult<Json<serde_json::Value>> {
    require_role(auth.user.role, &[UserRole::Admin, UserRole::Editor])?;
    let target_id = query.target_id.trim();
    if target_id.is_empty() {
        return Err(validation("targetId must not be empty"));
    }
    let limit = query.limit.unwrap_or(20).clamp(1, 200);
    let runs = state
        .store()
        .list_contract_check_runs(query.target_type, target_id, limit)
        .await
        .map_err(ApiFailure::from)?;
    let dtos: Vec<ContractCheckRunDto> = runs.into_iter().map(ContractCheckRunDto::from).collect();
    Ok(Json(serde_json::json!({ "runs": dtos })))
}
