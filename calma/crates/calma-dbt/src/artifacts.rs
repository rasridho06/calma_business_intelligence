//! Native Rust parser for `dbt-core` `manifest.json` (v10–v12) and
//! `run_results.json` (v4–v6) (`Spec 02 FR-7`, `FR-8`, `AC-6`).

use std::collections::{BTreeMap, HashMap};

use calma_store::{DbtNodeColumnRecord, DbtNodeRecord, DbtResourceType, DbtRunNodeResultRecord};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::error::DbtError;

/// Hard artifact upload ceiling (`NFR-3`: 50 MiB).
pub const MAX_ARTIFACT_BYTES: usize = 52_428_800;

/// Parsed catalog snapshot produced by [`parse_manifest_json`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedManifest {
    pub manifest_hash: String,
    pub schema_version: String,
    pub nodes: Vec<DbtNodeRecord>,
    pub columns: Vec<DbtNodeColumnRecord>,
}

impl ParsedManifest {
    /// Replaces `secret` in every free-text field before it is persisted (`NFR-1`).
    pub fn redact(&mut self, secret: &str) {
        if secret.is_empty() {
            return;
        }
        let scrub = |s: &mut String| {
            if s.contains(secret) {
                *s = s.replace(secret, "[REDACTED]");
            }
        };
        for n in &mut self.nodes {
            n.description.iter_mut().for_each(scrub);
            n.raw_sql.iter_mut().for_each(scrub);
            n.compiled_sql.iter_mut().for_each(scrub);
            n.tags.iter_mut().for_each(scrub);
        }
        for c in &mut self.columns {
            c.description.iter_mut().for_each(scrub);
            c.accepted_values.iter_mut().flatten().for_each(scrub);
        }
    }
}

fn check_manifest_schema_version(doc: &Value) -> Result<String, DbtError> {
    let uri = doc
        .pointer("/metadata/dbt_schema_version")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DbtError::Validation("manifest.json is missing metadata.dbt_schema_version".to_string())
        })?;
    for ver in ["v10", "v11", "v12"] {
        if uri.ends_with(&format!("/dbt/manifest/{ver}.json")) {
            return Ok(ver.to_string());
        }
    }
    Err(DbtError::UnsupportedArtifactVersion(format!(
        "unsupported manifest.json schema version '{uri}': expected v10, v11, or v12"
    )))
}

fn check_run_results_schema_version(doc: &Value) -> Result<String, DbtError> {
    let uri = doc
        .pointer("/metadata/dbt_schema_version")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            DbtError::Validation(
                "run_results.json is missing metadata.dbt_schema_version".to_string(),
            )
        })?;
    for ver in ["v4", "v5", "v6"] {
        if uri.ends_with(&format!("/dbt/run-results/{ver}.json")) {
            return Ok(ver.to_string());
        }
    }
    Err(DbtError::UnsupportedArtifactVersion(format!(
        "unsupported run_results.json schema version '{uri}': expected v4, v5, or v6"
    )))
}

fn str_field(obj: &serde_json::Map<String, Value>, key: &str) -> Option<String> {
    obj.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

fn string_array_field(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn parse_declared_columns(
    project_id: &str,
    unique_id: &str,
    obj: &serde_json::Map<String, Value>,
) -> Vec<DbtNodeColumnRecord> {
    let Some(cols_map) = obj.get("columns").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = cols_map.keys().collect();
    keys.sort();
    let mut out = Vec::with_capacity(keys.len());
    for (idx, col_key) in keys.into_iter().enumerate() {
        let Some(col_obj) = cols_map.get(col_key).and_then(Value::as_object) else {
            continue;
        };
        let col_name = str_field(col_obj, "name").unwrap_or_else(|| col_key.clone());
        let data_type = str_field(col_obj, "data_type");
        let description = str_field(col_obj, "description");

        let mut not_null = false;
        let mut is_unique = false;
        if let Some(constraints) = col_obj.get("constraints").and_then(Value::as_array) {
            for c in constraints {
                let ctype = c
                    .get("type")
                    .and_then(Value::as_str)
                    .map(|s| s.to_ascii_lowercase());
                match ctype.as_deref() {
                    Some("not_null") => not_null = true,
                    Some("unique") => is_unique = true,
                    Some("primary_key") => {
                        not_null = true;
                        is_unique = true;
                    }
                    _ => {}
                }
            }
        }

        out.push(DbtNodeColumnRecord {
            project_id: project_id.to_string(),
            unique_id: unique_id.to_string(),
            column_name: col_name,
            ordinal: idx as i64,
            data_type,
            description,
            not_null,
            is_unique,
            accepted_values: None,
        });
    }
    out
}

/// Parses a `dbt-core` `manifest.json` (v10–v12) into `dbt_nodes` and
/// `dbt_node_columns`, synthesizing column constraints from both model
/// `columns[].constraints` and attached generic `test.*` nodes (`FR-7`, `AC-6`).
pub fn parse_manifest_json(
    project_id: &str,
    bytes: &[u8],
    updated_at: &str,
) -> Result<ParsedManifest, DbtError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(DbtError::ByteLimitExceeded(format!(
            "manifest.json exceeds ceiling of {MAX_ARTIFACT_BYTES} bytes"
        )));
    }
    let doc: Value = serde_json::from_slice(bytes)
        .map_err(|e| DbtError::Validation(format!("invalid manifest.json: {e}")))?;
    let schema_version = check_manifest_schema_version(&doc)?;
    let manifest_hash = hex::encode(Sha256::digest(bytes));

    let mut nodes = Vec::new();
    let mut cols_by_node: BTreeMap<String, Vec<DbtNodeColumnRecord>> = BTreeMap::new();

    // 1. Parse `sources`
    if let Some(sources) = doc.get("sources").and_then(Value::as_object) {
        let mut keys: Vec<&String> = sources.keys().collect();
        keys.sort();
        for key in keys {
            let Some(obj) = sources.get(key).and_then(Value::as_object) else {
                continue;
            };
            let unique_id = str_field(obj, "unique_id").unwrap_or_else(|| key.clone());
            let name = str_field(obj, "name").unwrap_or_else(|| unique_id.clone());
            let package_name = str_field(obj, "package_name").unwrap_or_default();
            let database_name = str_field(obj, "database");
            let schema_name = str_field(obj, "schema").unwrap_or_default();
            let relation_name = str_field(obj, "identifier").unwrap_or_else(|| name.clone());
            let description = str_field(obj, "description");
            let tags = string_array_field(obj.get("tags"));

            let cols = parse_declared_columns(project_id, &unique_id, obj);
            cols_by_node.insert(unique_id.clone(), cols);

            nodes.push(DbtNodeRecord {
                project_id: project_id.to_string(),
                unique_id,
                resource_type: DbtResourceType::Source,
                package_name,
                name,
                database_name,
                schema_name,
                relation_name,
                materialization: None,
                description,
                tags,
                contract_enforced: false,
                raw_sql: None,
                compiled_sql: None,
                depends_on: Vec::new(),
                updated_at: updated_at.to_string(),
            });
        }
    }

    // 2. Parse `nodes` (model, seed, snapshot, test) and collect generic schema tests
    struct GenericTestConstraint {
        attached_node: String,
        column_name: String,
        test_name: String,
        accepted_values: Option<Vec<String>>,
    }
    let mut generic_tests = Vec::new();

    if let Some(node_map) = doc.get("nodes").and_then(Value::as_object) {
        let mut keys: Vec<&String> = node_map.keys().collect();
        keys.sort();
        for key in keys {
            let Some(raw_node) = node_map.get(key) else {
                continue;
            };
            let Some(obj) = raw_node.as_object() else {
                continue;
            };
            let Some(rt_str) = obj.get("resource_type").and_then(Value::as_str) else {
                continue;
            };
            let resource_type = match rt_str {
                "model" => DbtResourceType::Model,
                "seed" => DbtResourceType::Seed,
                "snapshot" => DbtResourceType::Snapshot,
                "test" => DbtResourceType::Test,
                _ => continue,
            };
            let unique_id = str_field(obj, "unique_id").unwrap_or_else(|| key.clone());
            let name = str_field(obj, "name").unwrap_or_else(|| unique_id.clone());
            let package_name = str_field(obj, "package_name").unwrap_or_default();
            let database_name = str_field(obj, "database");
            let schema_name = str_field(obj, "schema").unwrap_or_default();
            let relation_name = str_field(obj, "alias").unwrap_or_else(|| name.clone());
            let materialization = raw_node
                .pointer("/config/materialized")
                .and_then(Value::as_str)
                .map(str::to_string);
            let contract_enforced = raw_node
                .pointer("/config/contract/enforced")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let description = str_field(obj, "description");
            let tags = string_array_field(obj.get("tags"));
            let raw_sql = str_field(obj, "raw_code").or_else(|| str_field(obj, "raw_sql"));
            let compiled_sql =
                str_field(obj, "compiled_code").or_else(|| str_field(obj, "compiled_sql"));
            let depends_on = string_array_field(raw_node.pointer("/depends_on/nodes"));

            if resource_type != DbtResourceType::Test {
                let cols = parse_declared_columns(project_id, &unique_id, obj);
                cols_by_node.insert(unique_id.clone(), cols);
            } else if let Some(test_name) = raw_node
                .pointer("/test_metadata/name")
                .and_then(Value::as_str)
                .map(|s| s.to_ascii_lowercase())
            {
                let attached = str_field(obj, "attached_node").or_else(|| {
                    if depends_on.len() == 1 {
                        Some(depends_on[0].clone())
                    } else {
                        None
                    }
                });
                let col_name = str_field(obj, "column_name").or_else(|| {
                    raw_node
                        .pointer("/test_metadata/kwargs/column_name")
                        .and_then(Value::as_str)
                        .map(|s| s.trim().to_string())
                        .filter(|s| !s.is_empty())
                });
                if let (Some(attached_node), Some(column_name)) = (attached, col_name) {
                    let accepted_values = if test_name == "accepted_values" {
                        raw_node
                            .pointer("/test_metadata/kwargs/values")
                            .and_then(Value::as_array)
                            .map(|arr| {
                                arr.iter()
                                    .filter_map(|v| match v {
                                        Value::String(s) => Some(s.clone()),
                                        Value::Number(n) => Some(n.to_string()),
                                        Value::Bool(b) => Some(b.to_string()),
                                        _ => None,
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .filter(|v| !v.is_empty())
                    } else {
                        None
                    };
                    generic_tests.push(GenericTestConstraint {
                        attached_node,
                        column_name,
                        test_name,
                        accepted_values,
                    });
                }
            }

            nodes.push(DbtNodeRecord {
                project_id: project_id.to_string(),
                unique_id,
                resource_type,
                package_name,
                name,
                database_name,
                schema_name,
                relation_name,
                materialization,
                description,
                tags,
                contract_enforced,
                raw_sql,
                compiled_sql,
                depends_on,
                updated_at: updated_at.to_string(),
            });
        }
    }

    // 3. Merge attached generic schema tests into `cols_by_node` (Review Focus #3)
    for gt in generic_tests {
        if let Some(col_list) = cols_by_node.get_mut(&gt.attached_node) {
            let existing = col_list
                .iter_mut()
                .find(|c| c.column_name.eq_ignore_ascii_case(&gt.column_name));
            let col = if let Some(col) = existing {
                col
            } else {
                let next_ord = col_list.len() as i64;
                col_list.push(DbtNodeColumnRecord {
                    project_id: project_id.to_string(),
                    unique_id: gt.attached_node.clone(),
                    column_name: gt.column_name.clone(),
                    ordinal: next_ord,
                    data_type: None,
                    description: None,
                    not_null: false,
                    is_unique: false,
                    accepted_values: None,
                });
                col_list.last_mut().unwrap()
            };
            match gt.test_name.as_str() {
                "not_null" => col.not_null = true,
                "unique" => col.is_unique = true,
                "accepted_values" => {
                    if let Some(vals) = gt.accepted_values {
                        col.accepted_values = Some(vals);
                    }
                }
                _ => {}
            }
        }
    }

    let columns: Vec<DbtNodeColumnRecord> = cols_by_node.into_values().flatten().collect();

    Ok(ParsedManifest {
        manifest_hash,
        schema_version,
        nodes,
        columns,
    })
}

fn redact_text(raw: &str, secrets: &[&str]) -> String {
    let mut out = raw.to_string();
    for secret in secrets {
        if !secret.is_empty() && out.contains(secret) {
            out = out.replace(secret, "[REDACTED]");
        }
    }
    out
}

/// Parses a `dbt-core` `run_results.json` (v4–v6) into `dbt_run_node_results`
/// records, redacting any secret strings from `message` (`FR-7`, `NFR-1`).
pub fn parse_run_results_json(
    run_id: &str,
    bytes: &[u8],
    redact_secrets: &[&str],
) -> Result<Vec<DbtRunNodeResultRecord>, DbtError> {
    if bytes.len() > MAX_ARTIFACT_BYTES {
        return Err(DbtError::ByteLimitExceeded(format!(
            "run_results.json exceeds ceiling of {MAX_ARTIFACT_BYTES} bytes"
        )));
    }
    let doc: Value = serde_json::from_slice(bytes)
        .map_err(|e| DbtError::Validation(format!("invalid run_results.json: {e}")))?;
    let _schema_version = check_run_results_schema_version(&doc)?;

    let results_arr = doc
        .get("results")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            DbtError::Validation("run_results.json is missing 'results' array".to_string())
        })?;

    let mut by_id: HashMap<String, usize> = HashMap::new();
    let mut out: Vec<DbtRunNodeResultRecord> = Vec::with_capacity(results_arr.len());

    for item in results_arr {
        let Some(obj) = item.as_object() else {
            continue;
        };
        let Some(unique_id) = str_field(obj, "unique_id") else {
            continue;
        };
        let resource_type = unique_id.split('.').next().unwrap_or("model").to_string();
        let status = str_field(obj, "status").unwrap_or_else(|| "unknown".to_string());
        let execution_time_ms = obj
            .get("execution_time")
            .and_then(Value::as_f64)
            .map(|secs| (secs.max(0.0) * 1000.0).round() as i64)
            .unwrap_or(0);
        let rows_affected = item
            .pointer("/adapter_response/rows_affected")
            .and_then(Value::as_i64);
        let failures = obj.get("failures").and_then(Value::as_i64);
        let message = obj
            .get("message")
            .and_then(Value::as_str)
            .map(|m| redact_text(m, redact_secrets));

        let record = DbtRunNodeResultRecord {
            run_id: run_id.to_string(),
            unique_id: unique_id.clone(),
            resource_type,
            status,
            execution_time_ms,
            rows_affected,
            failures,
            message,
        };
        if let Some(&idx) = by_id.get(&unique_id) {
            out[idx] = record;
        } else {
            by_id.insert(unique_id, out.len());
            out.push(record);
        }
    }

    Ok(out)
}
