//! Refresh of the stored table list (`data_source_tables`) after a run changed
//! a warehouse (`Spec 02 FR-9`, `FR-17`).

use std::collections::HashMap;

use calma_core::{HostAllowlist, SecretString};
use calma_store::{ConnectorRecord, ConnectorRepo, DiscoveredColumn, DiscoveredTable};
use uuid::Uuid;

use crate::{EngineContext, EngineRegistry};

/// Reads the tables of a connector again. A failure is only logged: the run that
/// asked for the refresh has already done its work.
pub async fn refresh_catalog<S: ConnectorRepo + Sync>(
    store: &S,
    connector: &ConnectorRecord,
    secret: SecretString,
    allowlist: Option<&HostAllowlist>,
    discovered_at: &str,
) {
    let registry = EngineRegistry::with_default_engines();
    let Ok(engine) = registry.engine_for(&connector.connector_type) else {
        return;
    };
    let ctx = EngineContext::new(connector, secret, allowlist);
    let tables = match engine.discover(&ctx).await {
        Ok(tables) => tables,
        Err(err) => {
            tracing::warn!(connector_id = %connector.id, error = ?err, "failed to refresh the catalog");
            return;
        }
    };
    let stored = async {
        let existing = store.list_discovered_tables(&connector.id).await?;
        let merged = merge_discovered_tables(&connector.id, &existing, tables, discovered_at);
        store
            .replace_discovered_tables(&connector.id, &merged)
            .await
    };
    if let Err(err) = stored.await {
        tracing::warn!(connector_id = %connector.id, error = %err, "failed to store the catalog");
    }
}

/// Merges freshly discovered warehouse tables with existing `data_source_tables`
/// rows, preserving stable table `id` and admin `is_queryable` ACLs (Critical #1).
pub fn merge_discovered_tables(
    connector_id: &str,
    existing: &[DiscoveredTable],
    incoming: Vec<crate::DiscoveredTable>,
    updated_at: &str,
) -> Vec<DiscoveredTable> {
    let existing_by_key: HashMap<(&str, &str), &DiscoveredTable> = existing
        .iter()
        .map(|t| ((t.schema_name.as_str(), t.name.as_str()), t))
        .collect();
    incoming
        .into_iter()
        .map(|t| {
            let prev = existing_by_key
                .get(&(t.schema_name.as_str(), t.name.as_str()))
                .copied();
            DiscoveredTable {
                id: prev
                    .map(|p| p.id.clone())
                    .unwrap_or_else(|| Uuid::new_v4().to_string()),
                connector_id: connector_id.to_string(),
                schema_name: t.schema_name,
                name: t.name,
                table_type: t.table_type,
                row_count: t.row_count,
                file_path: prev.and_then(|p| p.file_path.clone()),
                columns: t
                    .columns
                    .into_iter()
                    .map(|c| DiscoveredColumn {
                        name: c.name,
                        data_type: c.data_type,
                        nullable: c.nullable,
                        is_primary_key: c.is_primary_key,
                    })
                    .collect(),
                is_queryable: prev.map(|p| p.is_queryable).unwrap_or(true),
                updated_at: updated_at.to_string(),
            }
        })
        .collect()
}
