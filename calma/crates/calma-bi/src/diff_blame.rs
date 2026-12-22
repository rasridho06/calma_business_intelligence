//! Stable-ID structural diff, newest-to-oldest field blame, and rollback planning (`FR-17`, `FR-18`, `AC-12`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use calma_store::{AssetChangeHistoryRow, AssetKind, ChangeAction, TreeEntry};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::canonical::cmp_utf16;
use crate::error::BiError;

/// Kind of change reported for an asset between two commit trees.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DiffChangeKind {
    Added,
    Removed,
    Modified,
}

/// One field-level JSON-pointer diff between two versions of an asset.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FieldDiff {
    pub path: String,
    pub before: Value,
    pub after: Value,
}

/// Diff entry for a single BI asset between two commits.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetDiffEntry {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub change_kind: DiffChangeKind,
    pub field_diffs: Vec<FieldDiff>,
}

/// Blame attribution for a single stable-ID leaf path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BlameField {
    pub path: String,
    pub commit_id: String,
    pub author_email: String,
    pub message: String,
    pub updated_at: String,
}

/// Target selector for partial workspace rollback.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AssetTarget {
    pub asset_type: AssetKind,
    pub asset_id: String,
}

/// Planned VCS mutation produced by `plan_rollback_mutations`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlannedRollbackChange {
    pub asset_type: AssetKind,
    pub asset_id: String,
    pub action: ChangeAction,
    pub base_blob_hash: Option<String>,
    pub target_blob_hash: Option<String>,
    pub target_canonical_json: Option<String>,
}

fn escape_json_pointer(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}

fn join_pointer(segments: &[String]) -> String {
    let mut out = String::new();
    for seg in segments {
        out.push('/');
        out.push_str(&escape_json_pointer(seg));
    }
    out
}

fn project_keyed_array(items: &[Value], id_field: &str) -> Result<Value, BiError> {
    let mut map = Map::new();
    for item in items {
        let obj = item.as_object().ok_or_else(|| {
            BiError::Validation(format!("expected object in array keyed by '{id_field}'"))
        })?;
        let id = obj
            .get(id_field)
            .and_then(Value::as_str)
            .ok_or_else(|| BiError::Validation(format!("missing string key '{id_field}'")))?;
        let mut projected = obj.clone();
        projected.remove(id_field);
        map.insert(id.to_string(), Value::Object(projected));
    }
    Ok(Value::Object(map))
}

fn project_for_diff_blame(asset_type: AssetKind, value: &Value) -> Result<Value, BiError> {
    let Some(obj) = value.as_object() else {
        return Ok(value.clone());
    };
    match asset_type {
        AssetKind::Dashboard => {
            let mut out = obj.clone();
            if let Some(Value::Array(layout)) = obj.get("layout") {
                out.insert("layout".into(), project_keyed_array(layout, "chartId")?);
            }
            if let Some(Value::Array(filters)) = obj.get("filters") {
                out.insert("filters".into(), project_keyed_array(filters, "id")?);
            }
            Ok(Value::Object(out))
        }
        AssetKind::Dataset => {
            let Some(Value::Object(contract)) = obj.get("contract") else {
                return Ok(value.clone());
            };
            let mut out = obj.clone();
            let mut contract_out = contract.clone();
            if let Some(Value::Array(columns)) = contract.get("columns") {
                contract_out.insert("columns".into(), project_keyed_array(columns, "name")?);
            }
            out.insert("contract".into(), Value::Object(contract_out));
            Ok(Value::Object(out))
        }
        _ => Ok(value.clone()),
    }
}

fn parse_and_project(asset_type: AssetKind, json_str: &str) -> Result<Value, BiError> {
    let parsed: Value = serde_json::from_str(json_str)
        .map_err(|e| BiError::Validation(format!("invalid canonical JSON: {e}")))?;
    project_for_diff_blame(asset_type, &parsed)
}

fn parse_opt_project(
    asset_type: AssetKind,
    json_opt: Option<&str>,
) -> Result<Option<Value>, BiError> {
    json_opt
        .map(|s| parse_and_project(asset_type, s))
        .transpose()
}

fn index_blobs(blobs: &[(TreeEntry, String)]) -> HashMap<(AssetKind, &str), (&TreeEntry, &str)> {
    blobs
        .iter()
        .map(|(e, j)| ((e.asset_type, e.asset_id.as_str()), (e, j.as_str())))
        .collect()
}

fn sorted_tree_keys<'a>(
    a: impl Iterator<Item = (AssetKind, &'a str)>,
    b: impl Iterator<Item = (AssetKind, &'a str)>,
) -> Vec<(AssetKind, &'a str)> {
    let mut keys: Vec<_> = a.chain(b).collect::<BTreeSet<_>>().into_iter().collect();
    keys.sort_by(|x, y| (x.0.as_str(), x.1).cmp(&(y.0.as_str(), y.1)));
    keys
}

fn sorted_union_keys<'a>(
    a: impl Iterator<Item = &'a str>,
    b: impl Iterator<Item = &'a str>,
) -> Vec<&'a str> {
    let mut keys: Vec<&str> = a.chain(b).collect::<BTreeSet<_>>().into_iter().collect();
    keys.sort_by(|x, y| cmp_utf16(x, y));
    keys
}

fn collect_diff_fields(
    path: &str,
    before: Option<&Value>,
    after: Option<&Value>,
    out: &mut Vec<FieldDiff>,
) {
    if before == after {
        return;
    }
    match (before, after) {
        (Some(Value::Object(b)), Some(Value::Object(a))) => {
            for key in sorted_union_keys(b.keys().map(String::as_str), a.keys().map(String::as_str))
            {
                let child = format!("{path}/{}", escape_json_pointer(key));
                collect_diff_fields(&child, b.get(key), a.get(key), out);
            }
        }
        (None, Some(Value::Object(m))) | (Some(Value::Object(m)), None) if !m.is_empty() => {
            let added = before.is_none();
            for key in sorted_union_keys(m.keys().map(String::as_str), std::iter::empty()) {
                let child = format!("{path}/{}", escape_json_pointer(key));
                if let Some(val) = m.get(key) {
                    if added {
                        collect_diff_fields(&child, None, Some(val), out);
                    } else {
                        collect_diff_fields(&child, Some(val), None, out);
                    }
                }
            }
        }
        (Some(Value::Array(b)), Some(Value::Array(a))) if !b.is_empty() || !a.is_empty() => {
            for idx in 0..b.len().max(a.len()) {
                let child = format!("{path}/{idx}");
                collect_diff_fields(&child, b.get(idx), a.get(idx), out);
            }
        }
        _ => out.push(FieldDiff {
            path: path.to_string(),
            before: before.cloned().unwrap_or(Value::Null),
            after: after.cloned().unwrap_or(Value::Null),
        }),
    }
}

fn collect_leaves(
    value: &Value,
    segments: &mut Vec<String>,
    out: &mut BTreeMap<String, Vec<String>>,
) {
    match value {
        Value::Object(map) if !map.is_empty() => {
            for key in sorted_union_keys(map.keys().map(String::as_str), std::iter::empty()) {
                if let Some(val) = map.get(key) {
                    segments.push(key.to_string());
                    collect_leaves(val, segments, out);
                    segments.pop();
                }
            }
        }
        Value::Array(items) if !items.is_empty() => {
            for (idx, item) in items.iter().enumerate() {
                segments.push(idx.to_string());
                collect_leaves(item, segments, out);
                segments.pop();
            }
        }
        _ => {
            out.insert(join_pointer(segments), segments.clone());
        }
    }
}

fn get_by_segments<'a>(root: Option<&'a Value>, segments: &[String]) -> Option<&'a Value> {
    let mut cur = root?;
    for seg in segments {
        match cur {
            Value::Object(map) => cur = map.get(seg)?,
            Value::Array(items) => cur = items.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        }
    }
    Some(cur)
}

/// Computes structural diffs between two commit trees, skipping identical `blob_hash`es in O(1).
pub fn compute_structural_diff(
    from_blobs: &[(TreeEntry, String)],
    to_blobs: &[(TreeEntry, String)],
) -> Result<Vec<AssetDiffEntry>, BiError> {
    let from_map = index_blobs(from_blobs);
    let to_map = index_blobs(to_blobs);
    let mut entries = Vec::new();
    for key in sorted_tree_keys(from_map.keys().copied(), to_map.keys().copied()) {
        let (asset_type, asset_id) = key;
        let (change_kind, before_json, after_json) = match (from_map.get(&key), to_map.get(&key)) {
            (Some((fe, fj)), Some((te, tj))) => {
                if fe.blob_hash == te.blob_hash {
                    continue;
                }
                (DiffChangeKind::Modified, Some(*fj), Some(*tj))
            }
            (None, Some((_, tj))) => (DiffChangeKind::Added, None, Some(*tj)),
            (Some((_, fj)), None) => (DiffChangeKind::Removed, Some(*fj), None),
            (None, None) => continue,
        };
        let before = parse_opt_project(asset_type, before_json)?;
        let after = parse_opt_project(asset_type, after_json)?;
        let mut field_diffs = Vec::new();
        collect_diff_fields("", before.as_ref(), after.as_ref(), &mut field_diffs);
        if change_kind != DiffChangeKind::Modified || !field_diffs.is_empty() {
            entries.push(AssetDiffEntry {
                asset_type,
                asset_id: asset_id.to_string(),
                change_kind,
                field_diffs,
            });
        }
    }
    Ok(entries)
}

/// Walks `history_newest_first` and attributes every current leaf path to the newest change
/// where `before_leaf != after_leaf`, stopping early once all leaves are attributed.
pub fn compute_field_blame(
    asset_type: AssetKind,
    current_canonical_json: &str,
    history_newest_first: &[AssetChangeHistoryRow],
) -> Result<Vec<BlameField>, BiError> {
    let current = parse_and_project(asset_type, current_canonical_json)?;
    let mut unresolved = BTreeMap::new();
    let mut segs = Vec::new();
    collect_leaves(&current, &mut segs, &mut unresolved);

    let mut resolved: BTreeMap<String, BlameField> = BTreeMap::new();
    for row in history_newest_first {
        if unresolved.is_empty() {
            break;
        }
        if row.action == ChangeAction::Delete {
            continue;
        }
        let before = parse_opt_project(asset_type, row.before_canonical_json.as_deref())?;
        let after = parse_opt_project(asset_type, row.after_canonical_json.as_deref())?;

        let newly_resolved: Vec<String> = unresolved
            .iter()
            .filter(|(_, path_segs)| {
                get_by_segments(before.as_ref(), path_segs)
                    != get_by_segments(after.as_ref(), path_segs)
            })
            .map(|(path, _)| path.clone())
            .collect();

        for path in newly_resolved {
            unresolved.remove(&path);
            resolved.insert(
                path.clone(),
                BlameField {
                    path,
                    commit_id: row.commit_id.clone(),
                    author_email: row.author_email.clone(),
                    message: row.message.clone(),
                    updated_at: row.created_at.clone(),
                },
            );
        }
    }
    Ok(resolved.into_values().collect())
}

/// Plans full or partial rollback mutations from `head_blobs` back to `target_blobs`.
pub fn plan_rollback_mutations(
    head_blobs: &[(TreeEntry, String)],
    target_blobs: &[(TreeEntry, String)],
    targets: Option<&[AssetTarget]>,
) -> Result<Vec<PlannedRollbackChange>, BiError> {
    let head_map = index_blobs(head_blobs);
    let target_map = index_blobs(target_blobs);
    let keys = match targets {
        Some(list) => sorted_tree_keys(
            list.iter().map(|t| (t.asset_type, t.asset_id.as_str())),
            std::iter::empty(),
        ),
        None => sorted_tree_keys(head_map.keys().copied(), target_map.keys().copied()),
    };

    let mut planned = Vec::new();
    for key in keys {
        let (asset_type, asset_id) = key;
        let (action, base, target_hash, target_json) =
            match (head_map.get(&key), target_map.get(&key)) {
                (Some((he, _)), Some((te, tj))) if he.blob_hash == te.blob_hash => continue,
                (Some((he, _)), Some((te, tj))) => (
                    ChangeAction::Update,
                    Some(he.blob_hash.clone()),
                    Some(te.blob_hash.clone()),
                    Some((*tj).to_string()),
                ),
                (Some((he, _)), None) => {
                    (ChangeAction::Delete, Some(he.blob_hash.clone()), None, None)
                }
                (None, Some((te, tj))) => (
                    ChangeAction::Create,
                    None,
                    Some(te.blob_hash.clone()),
                    Some((*tj).to_string()),
                ),
                (None, None) => {
                    if targets.is_some() {
                        return Err(BiError::NotFound(format!(
                            "rollback target '{}:{}' does not exist in HEAD or target commit",
                            asset_type.as_str(),
                            asset_id
                        )));
                    }
                    continue;
                }
            };
        planned.push(PlannedRollbackChange {
            asset_type,
            asset_id: asset_id.to_string(),
            action,
            base_blob_hash: base,
            target_blob_hash: target_hash,
            target_canonical_json: target_json,
        });
    }
    Ok(planned)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::canonical::canonicalize_asset;

    fn blob(asset_type: AssetKind, asset_id: &str, raw: Value) -> (TreeEntry, String) {
        let (_, rec) = canonicalize_asset(asset_type, &raw).expect("canonicalize");
        (
            TreeEntry {
                asset_type,
                asset_id: asset_id.to_string(),
                blob_hash: rec.hash,
            },
            rec.canonical_json,
        )
    }

    #[test]
    fn diff_uses_stable_chart_id_paths_and_ignores_reorder() {
        let dash_v1 = blob(
            AssetKind::Dashboard,
            "sales",
            json!({
                "title": "Sales",
                "layout": [
                    { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 },
                    { "chartId": "chart-b", "x": 6, "y": 0, "w": 6, "h": 4 }
                ],
                "filters": [
                    { "id": "f/date~1", "column": "order_date", "operator": "gte" }
                ]
            }),
        );
        let dash_reordered = blob(
            AssetKind::Dashboard,
            "sales",
            json!({
                "title": "Sales",
                "layout": [
                    { "chartId": "chart-b", "x": 6, "y": 0, "w": 6, "h": 4 },
                    { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 }
                ],
                "filters": [
                    { "id": "f/date~1", "column": "order_date", "operator": "gte" }
                ]
            }),
        );
        assert!(compute_structural_diff(
            std::slice::from_ref(&dash_v1),
            std::slice::from_ref(&dash_reordered)
        )
        .expect("diff")
        .is_empty());

        let dash_v2 = blob(
            AssetKind::Dashboard,
            "sales",
            json!({
                "title": "Sales",
                "layout": [
                    { "chartId": "chart-b", "x": 6, "y": 0, "w": 12, "h": 4 },
                    { "chartId": "chart-a", "x": 0, "y": 0, "w": 6, "h": 4 }
                ],
                "filters": [
                    { "id": "f/date~1", "column": "created_at", "operator": "gte" }
                ]
            }),
        );
        let metric_v1 = blob(
            AssetKind::Metric,
            "gmv",
            json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(price)" }),
        );
        let metric_v2 = blob(
            AssetKind::Metric,
            "gmv",
            json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(net_price)" }),
        );
        let added = blob(
            AssetKind::Dataset,
            "new_ds",
            json!({ "name": "New", "connectorId": "pg1", "sql": "SELECT 1" }),
        );
        let removed = blob(
            AssetKind::Dataset,
            "old_ds",
            json!({ "name": "Old", "connectorId": "pg1", "sql": "SELECT 2" }),
        );

        let entries =
            compute_structural_diff(&[dash_v1, metric_v1, removed], &[dash_v2, metric_v2, added])
                .expect("diff");

        assert_eq!(entries.len(), 4);

        let dash_entry = entries
            .iter()
            .find(|e| e.asset_id == "sales")
            .expect("sales diff");
        assert_eq!(dash_entry.change_kind, DiffChangeKind::Modified);
        assert_eq!(
            dash_entry.field_diffs,
            vec![
                FieldDiff {
                    path: "/filters/f~1date~01/column".into(),
                    before: json!("order_date"),
                    after: json!("created_at"),
                },
                FieldDiff {
                    path: "/layout/chart-b/w".into(),
                    before: json!(6),
                    after: json!(12),
                },
            ]
        );

        let metric_entry = entries
            .iter()
            .find(|e| e.asset_id == "gmv")
            .expect("gmv diff");
        assert_eq!(metric_entry.change_kind, DiffChangeKind::Modified);
        assert_eq!(
            metric_entry.field_diffs,
            vec![FieldDiff {
                path: "/expression".into(),
                before: json!("SUM(price)"),
                after: json!("SUM(net_price)"),
            }]
        );

        assert_eq!(
            entries
                .iter()
                .find(|e| e.asset_id == "new_ds")
                .expect("added")
                .change_kind,
            DiffChangeKind::Added
        );
        assert_eq!(
            entries
                .iter()
                .find(|e| e.asset_id == "old_ds")
                .expect("removed")
                .change_kind,
            DiffChangeKind::Removed
        );
    }

    #[test]
    fn blame_attributes_untouched_fields_to_alice_and_edited_to_bob_with_early_stop() {
        let (_, c1) = canonicalize_asset(
            AssetKind::Metric,
            &json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(price)" }),
        )
        .expect("c1");
        let (_, c2) = canonicalize_asset(
            AssetKind::Metric,
            &json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(net_price)" }),
        )
        .expect("c2");

        let mut history = vec![
            AssetChangeHistoryRow {
                commit_id: "c2".into(),
                author_email: "bob@example.com".into(),
                message: "Use net price".into(),
                created_at: "2026-12-22T02:00:00Z".into(),
                action: ChangeAction::Update,
                before_canonical_json: Some(c1.canonical_json.clone()),
                after_canonical_json: Some(c2.canonical_json.clone()),
            },
            AssetChangeHistoryRow {
                commit_id: "c1".into(),
                author_email: "alice@example.com".into(),
                message: "Create GMV metric".into(),
                created_at: "2026-12-22T01:00:00Z".into(),
                action: ChangeAction::Create,
                before_canonical_json: None,
                after_canonical_json: Some(c1.canonical_json),
            },
        ];
        // Poison row that must never be visited because all leaves are resolved at c1.
        history.push(AssetChangeHistoryRow {
            commit_id: "c0".into(),
            author_email: "should-not-visit@example.com".into(),
            message: "Poison".into(),
            created_at: "2026-12-21T00:00:00Z".into(),
            action: ChangeAction::Update,
            before_canonical_json: Some("{invalid-json".into()),
            after_canonical_json: Some("{invalid-json".into()),
        });

        let blame = compute_field_blame(AssetKind::Metric, &c2.canonical_json, &history)
            .expect("blame stops early before poison row");

        let expr = blame
            .iter()
            .find(|b| b.path == "/expression")
            .expect("expr");
        assert_eq!(expr.commit_id, "c2");
        assert_eq!(expr.author_email, "bob@example.com");

        let name = blame.iter().find(|b| b.path == "/name").expect("name");
        assert_eq!(name.commit_id, "c1");
        assert_eq!(name.author_email, "alice@example.com");

        let ds = blame
            .iter()
            .find(|b| b.path == "/datasetId")
            .expect("datasetId");
        assert_eq!(ds.commit_id, "c1");
        assert_eq!(ds.author_email, "alice@example.com");
    }

    #[test]
    fn plan_rollback_supports_partial_and_full_workspace_rollback() {
        let gmv_c1 = blob(
            AssetKind::Metric,
            "gmv",
            json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(price)" }),
        );
        let gmv_c2 = blob(
            AssetKind::Metric,
            "gmv",
            json!({ "name": "GMV", "datasetId": "orders", "expression": "SUM(net_price)" }),
        );
        let dash_c1 = blob(
            AssetKind::Dashboard,
            "sales",
            json!({ "title": "Sales v1", "layout": [], "filters": [] }),
        );
        let dash_c2 = blob(
            AssetKind::Dashboard,
            "sales",
            json!({ "title": "Sales v2", "layout": [], "filters": [] }),
        );
        let chart_c2_only = blob(
            AssetKind::Chart,
            "new_chart",
            json!({
                "name": "New Chart",
                "datasetId": "orders",
                "chartType": "bar",
                "metricIds": ["gmv"],
                "dimensionColumns": []
            }),
        );

        let head = vec![gmv_c2.clone(), dash_c2.clone(), chart_c2_only.clone()];
        let target = vec![gmv_c1.clone(), dash_c1.clone()];

        // Partial rollback only reverts metric:gmv.
        let partial = plan_rollback_mutations(
            &head,
            &target,
            Some(&[AssetTarget {
                asset_type: AssetKind::Metric,
                asset_id: "gmv".into(),
            }]),
        )
        .expect("partial");
        assert_eq!(partial.len(), 1);
        assert_eq!(partial[0].asset_type, AssetKind::Metric);
        assert_eq!(partial[0].asset_id, "gmv");
        assert_eq!(partial[0].action, ChangeAction::Update);
        assert_eq!(
            partial[0].base_blob_hash.as_deref(),
            Some(gmv_c2.0.blob_hash.as_str())
        );
        assert_eq!(
            partial[0].target_blob_hash.as_deref(),
            Some(gmv_c1.0.blob_hash.as_str())
        );

        // Full rollback reverts both modified assets and deletes chart added after C1.
        let full = plan_rollback_mutations(&head, &target, None).expect("full");
        assert_eq!(full.len(), 3);
        let deleted = full
            .iter()
            .find(|c| c.asset_id == "new_chart")
            .expect("deleted");
        assert_eq!(deleted.action, ChangeAction::Delete);
        assert_eq!(deleted.target_blob_hash, None);
        assert_eq!(deleted.target_canonical_json, None);
    }

    #[test]
    fn explicit_null_key_is_distinguished_from_absent_in_diff_and_blame() {
        let base = blob(
            AssetKind::Chart,
            "c1",
            json!({
                "name": "Revenue",
                "datasetId": "orders",
                "chartType": "bar",
                "metricIds": ["gmv"],
                "dimensionColumns": [],
                "echartsOptions": {}
            }),
        );
        let with_null = blob(
            AssetKind::Chart,
            "c1",
            json!({
                "name": "Revenue",
                "datasetId": "orders",
                "chartType": "bar",
                "metricIds": ["gmv"],
                "dimensionColumns": [],
                "echartsOptions": { "tooltip": null }
            }),
        );
        let without_opts = blob(
            AssetKind::Chart,
            "c1",
            json!({
                "name": "Revenue",
                "datasetId": "orders",
                "chartType": "bar",
                "metricIds": ["gmv"],
                "dimensionColumns": []
            }),
        );

        // Adding explicit null inside existing object emits Modified + FieldDiff.
        let added = compute_structural_diff(
            std::slice::from_ref(&base),
            std::slice::from_ref(&with_null),
        )
        .expect("diff add null");
        assert_eq!(added.len(), 1);
        assert_eq!(added[0].change_kind, DiffChangeKind::Modified);
        assert_eq!(
            added[0].field_diffs,
            vec![FieldDiff {
                path: "/echartsOptions/tooltip".into(),
                before: Value::Null,
                after: Value::Null,
            }]
        );

        // Removing explicit null emits Modified + FieldDiff.
        let removed = compute_structural_diff(
            std::slice::from_ref(&with_null),
            std::slice::from_ref(&base),
        )
        .expect("diff remove null");
        assert_eq!(removed.len(), 1);
        assert_eq!(removed[0].change_kind, DiffChangeKind::Modified);
        assert_eq!(
            removed[0].field_diffs,
            vec![FieldDiff {
                path: "/echartsOptions/tooltip".into(),
                before: Value::Null,
                after: Value::Null,
            }]
        );

        // Adding echartsOptions with only a null key also emits Modified + FieldDiff.
        let added_obj = compute_structural_diff(
            std::slice::from_ref(&without_opts),
            std::slice::from_ref(&with_null),
        )
        .expect("diff add null obj");
        assert_eq!(added_obj.len(), 1);
        assert_eq!(added_obj[0].change_kind, DiffChangeKind::Modified);
        assert_eq!(
            added_obj[0].field_diffs,
            vec![FieldDiff {
                path: "/echartsOptions/tooltip".into(),
                before: Value::Null,
                after: Value::Null,
            }]
        );

        // Blame attributes /echartsOptions/tooltip to c2 and stops early before poison c0.
        let history = vec![
            AssetChangeHistoryRow {
                commit_id: "c2".into(),
                author_email: "bob@example.com".into(),
                message: "Disable tooltip".into(),
                created_at: "2026-12-22T02:00:00Z".into(),
                action: ChangeAction::Update,
                before_canonical_json: Some(base.1.clone()),
                after_canonical_json: Some(with_null.1.clone()),
            },
            AssetChangeHistoryRow {
                commit_id: "c1".into(),
                author_email: "alice@example.com".into(),
                message: "Create chart".into(),
                created_at: "2026-12-22T01:00:00Z".into(),
                action: ChangeAction::Create,
                before_canonical_json: None,
                after_canonical_json: Some(base.1),
            },
            AssetChangeHistoryRow {
                commit_id: "c0".into(),
                author_email: "poison@example.com".into(),
                message: "Poison".into(),
                created_at: "2026-12-21T00:00:00Z".into(),
                action: ChangeAction::Update,
                before_canonical_json: Some("{invalid-json".into()),
                after_canonical_json: Some("{invalid-json".into()),
            },
        ];

        let blame = compute_field_blame(AssetKind::Chart, &with_null.1, &history)
            .expect("blame attributes explicit null and stops early");
        let tooltip = blame
            .iter()
            .find(|b| b.path == "/echartsOptions/tooltip")
            .expect("tooltip blamed");
        assert_eq!(tooltip.commit_id, "c2");
        assert_eq!(tooltip.author_email, "bob@example.com");

        let name = blame
            .iter()
            .find(|b| b.path == "/name")
            .expect("name blamed");
        assert_eq!(name.commit_id, "c1");
        assert_eq!(name.author_email, "alice@example.com");
    }

    #[test]
    fn dataset_contract_preserves_spec01_blob_hash_and_projects_stable_column_diff_blame() {
        use crate::canonical::{canonicalize_asset, sha256_hex};
        use crate::models::{
            AssetPayload, ColumnContractDef, ContractColumnType, DatasetContractDef, DatasetDef,
            FreshnessContractDef,
        };

        // 1. Spec 01 DatasetDef without contract preserves exact JCS & SHA-256 hash (AC-10).
        let bare = DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT id, status FROM orders".into(),
            contract: None,
        };
        let (_, bare_blob) =
            canonicalize_asset(AssetKind::Dataset, &serde_json::to_value(&bare).unwrap()).unwrap();
        let expected_jcs =
            r#"{"connectorId":"c1","name":"Orders","sql":"SELECT id, status FROM orders"}"#;
        assert_eq!(bare_blob.canonical_json, expected_jcs);
        assert_eq!(bare_blob.hash, sha256_hex(expected_jcs.as_bytes()));

        // 2. Column reorder produces identical JCS & hash; duplicate column names & max_age_seconds=0 fail.
        let c2_order_a = DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT order_id, status FROM orders".into(),
            contract: Some(DatasetContractDef {
                columns: vec![
                    ColumnContractDef {
                        name: "status".into(),
                        expected_type: ContractColumnType::String,
                        nullable: false,
                        unique: None,
                        accepted_values: Some(vec!["paid".into(), "refunded".into()]),
                        description: None,
                    },
                    ColumnContractDef {
                        name: "order_id".into(),
                        expected_type: ContractColumnType::Int64,
                        nullable: false,
                        unique: Some(true),
                        accepted_values: None,
                        description: None,
                    },
                ],
                freshness: Some(FreshnessContractDef {
                    timestamp_column: "updated_at".into(),
                    max_age_seconds: 3600,
                }),
            }),
        };
        let c2_order_b = DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT order_id, status FROM orders".into(),
            contract: Some(DatasetContractDef {
                columns: vec![
                    ColumnContractDef {
                        name: "order_id".into(),
                        expected_type: ContractColumnType::Int64,
                        nullable: false,
                        unique: Some(true),
                        accepted_values: None,
                        description: None,
                    },
                    ColumnContractDef {
                        name: "status".into(),
                        expected_type: ContractColumnType::String,
                        nullable: false,
                        unique: None,
                        accepted_values: Some(vec!["paid".into(), "refunded".into()]),
                        description: None,
                    },
                ],
                freshness: Some(FreshnessContractDef {
                    timestamp_column: "updated_at".into(),
                    max_age_seconds: 3600,
                }),
            }),
        };
        let (_, blob_c2) = canonicalize_asset(
            AssetKind::Dataset,
            &serde_json::to_value(&c2_order_a).unwrap(),
        )
        .unwrap();
        let (_, blob_c2_reordered) = canonicalize_asset(
            AssetKind::Dataset,
            &serde_json::to_value(&c2_order_b).unwrap(),
        )
        .unwrap();
        assert_eq!(blob_c2.hash, blob_c2_reordered.hash);
        assert_eq!(blob_c2.canonical_json, blob_c2_reordered.canonical_json);

        let dup_col = AssetPayload::Dataset(DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT order_id FROM orders".into(),
            contract: Some(DatasetContractDef {
                columns: vec![
                    ColumnContractDef {
                        name: "order_id".into(),
                        expected_type: ContractColumnType::Int64,
                        nullable: false,
                        unique: None,
                        accepted_values: None,
                        description: None,
                    },
                    ColumnContractDef {
                        name: "ORDER_ID".into(),
                        expected_type: ContractColumnType::Int64,
                        nullable: false,
                        unique: None,
                        accepted_values: None,
                        description: None,
                    },
                ],
                freshness: None,
            }),
        });
        assert!(dup_col.validate_and_normalize().is_err());

        let zero_fresh = AssetPayload::Dataset(DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT order_id FROM orders".into(),
            contract: Some(DatasetContractDef {
                columns: vec![ColumnContractDef {
                    name: "order_id".into(),
                    expected_type: ContractColumnType::Int64,
                    nullable: false,
                    unique: None,
                    accepted_values: None,
                    description: None,
                }],
                freshness: Some(FreshnessContractDef {
                    timestamp_column: "updated_at".into(),
                    max_age_seconds: 0,
                }),
            }),
        });
        assert!(zero_fresh.validate_and_normalize().is_err());

        // 3. Diff C2 -> C3 emits /contract/columns/order_id/unique and blame attributes it to Bob (AC-10).
        let c3 = DatasetDef {
            name: "Orders".into(),
            description: None,
            connector_id: "c1".into(),
            sql: "SELECT order_id, status FROM orders".into(),
            contract: Some(DatasetContractDef {
                columns: vec![
                    ColumnContractDef {
                        name: "order_id".into(),
                        expected_type: ContractColumnType::Int64,
                        nullable: false,
                        unique: Some(false),
                        accepted_values: None,
                        description: None,
                    },
                    ColumnContractDef {
                        name: "status".into(),
                        expected_type: ContractColumnType::String,
                        nullable: false,
                        unique: None,
                        accepted_values: Some(vec!["paid".into(), "refunded".into()]),
                        description: None,
                    },
                ],
                freshness: Some(FreshnessContractDef {
                    timestamp_column: "updated_at".into(),
                    max_age_seconds: 3600,
                }),
            }),
        };
        let (_, blob_c3) =
            canonicalize_asset(AssetKind::Dataset, &serde_json::to_value(&c3).unwrap()).unwrap();

        let from_tree = vec![(
            TreeEntry {
                asset_type: AssetKind::Dataset,
                asset_id: "d1".into(),
                blob_hash: blob_c2.hash.clone(),
            },
            blob_c2.canonical_json.clone(),
        )];
        let to_tree = vec![(
            TreeEntry {
                asset_type: AssetKind::Dataset,
                asset_id: "d1".into(),
                blob_hash: blob_c3.hash.clone(),
            },
            blob_c3.canonical_json.clone(),
        )];
        let diff = compute_structural_diff(&from_tree, &to_tree).unwrap();
        assert_eq!(diff.len(), 1);
        assert_eq!(
            diff[0].field_diffs,
            vec![FieldDiff {
                path: "/contract/columns/order_id/unique".into(),
                before: Value::Bool(true),
                after: Value::Bool(false),
            }]
        );

        let history = vec![
            AssetChangeHistoryRow {
                commit_id: "c3".into(),
                author_email: "bob@example.com".into(),
                message: "Relax order_id uniqueness".into(),
                created_at: "2026-12-22T02:00:00Z".into(),
                action: ChangeAction::Update,
                before_canonical_json: Some(blob_c2.canonical_json.clone()),
                after_canonical_json: Some(blob_c3.canonical_json.clone()),
            },
            AssetChangeHistoryRow {
                commit_id: "c2".into(),
                author_email: "alice@example.com".into(),
                message: "Add dataset contract".into(),
                created_at: "2026-12-22T01:00:00Z".into(),
                action: ChangeAction::Create,
                before_canonical_json: None,
                after_canonical_json: Some(blob_c2.canonical_json),
            },
        ];
        let blame = compute_field_blame(AssetKind::Dataset, &blob_c3.canonical_json, &history)
            .expect("blame dataset contract");
        let unique_blame = blame
            .iter()
            .find(|b| b.path == "/contract/columns/order_id/unique")
            .expect("order_id/unique blamed");
        assert_eq!(unique_blame.commit_id, "c3");
        assert_eq!(unique_blame.author_email, "bob@example.com");

        let status_type_blame = blame
            .iter()
            .find(|b| b.path == "/contract/columns/status/expectedType")
            .expect("status/expectedType blamed");
        assert_eq!(status_type_blame.commit_id, "c2");
        assert_eq!(status_type_blame.author_email, "alice@example.com");
    }
}
