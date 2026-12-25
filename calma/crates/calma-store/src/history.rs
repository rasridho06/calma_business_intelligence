//! What the change and run history stores (`Spec 01B FR-3`–`FR-9`).
//!
//! Every function works inside the caller's transaction, so a change and its
//! record are saved together or not at all.

use calma_core::{ApiError, ErrorCode};
use serde_json::{json, Map, Value};
use sqlx::Sqlite;

use crate::models::{ConnectorRecord, DbtProjectRecord, Schedule, SyncPipeline};
use crate::sqlite::db_error;

pub(crate) type Tx<'a> = sqlx::Transaction<'a, Sqlite>;

/// The user-controlled fields of an object, named as in its API response.
/// Passwords, timestamps, and connection status are not part of it (`FR-6`).
pub(crate) type Definition = Map<String, Value>;

fn object(value: Value) -> Definition {
    match value {
        Value::Object(map) => map,
        _ => Map::new(),
    }
}

async fn owner(tx: &mut Tx<'_>, id: &str) -> Result<Value, ApiError> {
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM users WHERE id = ?")
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(db_error)?;
    Ok(json!({ "id": id, "name": name }))
}

pub(crate) fn connector_definition(c: &ConnectorRecord) -> Definition {
    object(json!({
        "name": c.name,
        "type": c.connector_type,
        "host": c.host,
        "port": c.port,
        "database": c.database_name,
        "schema": c.schema_name,
        "username": c.username,
        "tls": c.tls,
    }))
}

pub(crate) async fn pipeline_definition(
    tx: &mut Tx<'_>,
    p: &SyncPipeline,
) -> Result<Definition, ApiError> {
    Ok(object(json!({
        "name": p.name,
        "description": p.description,
        "owner": owner(tx, &p.owner_id).await?,
        "sourceConnectorId": p.source_connector_id,
        "sourceSchema": p.source_schema,
        "sourceTable": p.source_table,
        "targetConnectorId": p.target_connector_id,
        "targetDatabase": p.target_database,
        "targetTable": p.target_table,
        "primaryKey": p.primary_key,
        "mode": p.mode,
        "cursorColumn": p.cursor_column,
        "cursorType": p.cursor_type,
        "lastCursorValue": p.last_cursor_value,
        "schemaPolicy": p.schema_policy,
        "batchSize": p.batch_size,
        "cursorLookbackSeconds": p.cursor_lookback_seconds,
        "cursorSafetyLagSeconds": p.cursor_safety_lag_seconds,
        "excludeColumns": p.exclude_columns,
    })))
}

pub(crate) async fn project_definition(
    tx: &mut Tx<'_>,
    p: &DbtProjectRecord,
) -> Result<Definition, ApiError> {
    Ok(object(json!({
        "name": p.name,
        "description": p.description,
        "owner": owner(tx, &p.owner_id).await?,
        "sourceMode": p.source_mode.as_str(),
        "localPath": p.local_path,
        "bundleHash": p.bundle_hash,
        "dbtProjectName": p.dbt_project_name,
        "targetConnectorId": p.target_connector_id,
        "targetSchema": p.target_schema,
        "threads": p.threads,
        "timeoutSecs": p.timeout_secs,
        "allowNetworkPackages": p.allow_network_packages,
    })))
}

pub(crate) async fn schedule_definition(
    tx: &mut Tx<'_>,
    s: &Schedule,
) -> Result<Definition, ApiError> {
    Ok(object(json!({
        "name": s.name,
        "description": s.description,
        "owner": owner(tx, &s.owner_id).await?,
        "cron": s.cron,
        "timezone": s.timezone,
        "syncPipelineIds": s.targets.sync_pipeline_ids,
        "dbt": s.targets.dbt,
        "paused": s.paused,
        "alertsEnabled": s.alerts_enabled,
        "lateAfterMinutes": s.late_after_minutes,
    })))
}

/// One recorded field change.
pub(crate) fn change(field: impl Into<String>, before: Value, after: Value) -> Value {
    json!({ "field": field.into(), "before": before, "after": after })
}

/// The fields that differ between two definitions of the same kind.
pub(crate) fn changes(before: &Definition, after: &Definition) -> Vec<Value> {
    after
        .iter()
        .filter(|(field, value)| before.get(*field) != Some(value))
        .map(|(field, value)| {
            let old = before.get(field).cloned().unwrap_or(Value::Null);
            change(field, old, value.clone())
        })
        .collect()
}

/// Appends one audit event.
///
/// The time is taken here, while the write lock is held, so that the order of
/// the events is the order of the changes.
pub(crate) async fn record(
    tx: &mut Tx<'_>,
    actor_id: &str,
    action: &str,
    target_type: &str,
    target_id: &str,
    details: Value,
) -> Result<(), ApiError> {
    sqlx::query(
        "INSERT INTO audit_events
             (id, actor_id, action, target_type, target_id, details_json, created_at)
         VALUES (?, ?, ?, ?, ?, ?, strftime('%Y-%m-%dT%H:%M:%fZ', 'now'))",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(actor_id)
    .bind(action)
    .bind(target_type)
    .bind(target_id)
    .bind(details.to_string())
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    Ok(())
}

/// The details of a creation or deletion (`FR-4`).
pub(crate) fn full(definition: Definition) -> Value {
    json!({ "name": definition.get("name"), "definition": definition })
}

/// Hides a row and frees its name (`FR-7`). `table` is a constant of the caller.
pub(crate) async fn mark_deleted(
    tx: &mut Tx<'_>,
    table: &'static str,
    id: &str,
) -> Result<(), ApiError> {
    sqlx::query(sqlx::AssertSqlSafe(format!(
        "UPDATE {table}
         SET deleted_at = strftime('%Y-%m-%dT%H:%M:%fZ', 'now'), deleted_name = name, name = ?
         WHERE id = ? AND deleted_at IS NULL"
    )))
    .bind(format!("deleted:{}", uuid::Uuid::new_v4()))
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(db_error)?;
    Ok(())
}

/// Refuses a reference to a missing or deleted connector.
///
/// A deleted connector keeps its row, so the foreign key alone would accept it.
pub(crate) async fn ensure_connector_live(tx: &mut Tx<'_>, id: &str) -> Result<(), ApiError> {
    let live: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM connectors WHERE id = ? AND deleted_at IS NULL)",
    )
    .bind(id)
    .fetch_one(&mut **tx)
    .await
    .map_err(db_error)?;
    if live {
        Ok(())
    } else {
        Err(ApiError::new(
            409,
            ErrorCode::Conflict,
            "referenced record does not exist",
        ))
    }
}

async fn connector_ref(tx: &mut Tx<'_>, id: &str) -> Result<Value, ApiError> {
    let (name, kind): (String, String) =
        sqlx::query_as("SELECT name, type FROM connectors WHERE id = ?")
            .bind(id)
            .fetch_one(&mut **tx)
            .await
            .map_err(db_error)?;
    Ok(json!({ "connectorId": id, "connectorName": name, "connectorType": kind }))
}

/// The `RunDefinition` stored with a run (`FR-9`).
pub(crate) async fn run_definition(
    tx: &mut Tx<'_>,
    source_connector_id: Option<&str>,
    target_connector_id: &str,
    mut settings: Definition,
) -> Result<String, ApiError> {
    settings.remove("sourceConnectorId");
    settings.remove("targetConnectorId");
    let source = match source_connector_id {
        Some(id) => connector_ref(tx, id).await?,
        None => Value::Null,
    };
    let target = connector_ref(tx, target_connector_id).await?;
    Ok(json!({ "source": source, "target": target, "settings": settings }).to_string())
}
