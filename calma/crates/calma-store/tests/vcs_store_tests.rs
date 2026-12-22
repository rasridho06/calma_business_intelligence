//! Calma Spec 01 — Milestone M4 `WorkspaceRepo` store integration tests.
//!
//! Covers `0003_m4_bi_vcs.sql`, content-addressed `asset_blobs`, deterministic
//! `content_hash`, disjoint fast-forward vs `409 HEAD_MOVED` (`EC-3`, `AC-15`),
//! delete history preservation & published dashboard delete protection (`FR-15`,
//! `FR-17`), deterministic cursor pagination, newest-to-oldest asset change
//! history, published-title isolation (`AC-10`), and connector reference lookup
//! across both HEAD datasets and published dashboard commit trees (`FR-6`).

use calma_core::ErrorCode;
use calma_store::{
    compute_tree_content_hash, AssetBlobRecord, AssetKind, ChangeAction, ConnectorRecord,
    ConnectorRepo, DashboardReadRepo, NewWorkspaceCommit, PreparedAssetChange, SqliteStore,
    TreeEntry, User, UserRepo, UserRole, WorkspaceRepo,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const T0: &str = "2026-12-22T00:00:00.000Z";
const T1: &str = "2026-12-22T00:00:01.000Z";
const T2: &str = "2026-12-22T00:00:02.000Z";
const T3: &str = "2026-12-22T00:00:03.000Z";
const T4: &str = "2026-12-22T00:00:04.000Z";

fn sha256_hex(s: &str) -> String {
    hex::encode(Sha256::digest(s.as_bytes()))
}

fn make_blob(asset_type: AssetKind, canonical_json: String) -> AssetBlobRecord {
    let hash = sha256_hex(&canonical_json);
    AssetBlobRecord {
        hash,
        asset_type,
        canonical_json,
    }
}

fn dataset_change(
    id: &str,
    name: &str,
    connector_id: &str,
    sql: &str,
    action: ChangeAction,
    base_blob_hash: Option<String>,
) -> PreparedAssetChange {
    let canonical = serde_json::json!({
        "connectorId": connector_id,
        "name": name,
        "sql": sql
    })
    .to_string();
    let blob = if action == ChangeAction::Delete {
        None
    } else {
        Some(make_blob(AssetKind::Dataset, canonical))
    };
    PreparedAssetChange {
        asset_type: AssetKind::Dataset,
        asset_id: id.to_string(),
        action,
        base_blob_hash,
        after_blob: blob,
        head_name: if action == ChangeAction::Delete {
            None
        } else {
            Some(name.to_string())
        },
        connector_id: if action == ChangeAction::Delete {
            None
        } else {
            Some(connector_id.to_string())
        },
    }
}

fn metric_change(
    id: &str,
    name: &str,
    dataset_id: &str,
    expr: &str,
    action: ChangeAction,
    base_blob_hash: Option<String>,
) -> PreparedAssetChange {
    let canonical = serde_json::json!({
        "datasetId": dataset_id,
        "expression": expr,
        "name": name
    })
    .to_string();
    let blob = if action == ChangeAction::Delete {
        None
    } else {
        Some(make_blob(AssetKind::Metric, canonical))
    };
    PreparedAssetChange {
        asset_type: AssetKind::Metric,
        asset_id: id.to_string(),
        action,
        base_blob_hash,
        after_blob: blob,
        head_name: if action == ChangeAction::Delete {
            None
        } else {
            Some(name.to_string())
        },
        connector_id: None,
    }
}

fn chart_change(
    id: &str,
    name: &str,
    dataset_id: &str,
    metric_id: &str,
    chart_type: &str,
    action: ChangeAction,
    base_blob_hash: Option<String>,
) -> PreparedAssetChange {
    let canonical = serde_json::json!({
        "chartType": chart_type,
        "datasetId": dataset_id,
        "dimensionColumns": [],
        "metricIds": [metric_id],
        "name": name
    })
    .to_string();
    let blob = if action == ChangeAction::Delete {
        None
    } else {
        Some(make_blob(AssetKind::Chart, canonical))
    };
    PreparedAssetChange {
        asset_type: AssetKind::Chart,
        asset_id: id.to_string(),
        action,
        base_blob_hash,
        after_blob: blob,
        head_name: if action == ChangeAction::Delete {
            None
        } else {
            Some(name.to_string())
        },
        connector_id: None,
    }
}

fn dashboard_change(
    id: &str,
    title: &str,
    chart_ids: &[&str],
    action: ChangeAction,
    base_blob_hash: Option<String>,
) -> PreparedAssetChange {
    let layout: Vec<_> = chart_ids
        .iter()
        .enumerate()
        .map(|(i, cid)| {
            serde_json::json!({
                "chartId": cid,
                "h": 4,
                "w": 6,
                "x": (i as i64) * 6,
                "y": 0
            })
        })
        .collect();
    let canonical = serde_json::json!({
        "filters": [],
        "layout": layout,
        "title": title
    })
    .to_string();
    let blob = if action == ChangeAction::Delete {
        None
    } else {
        Some(make_blob(AssetKind::Dashboard, canonical))
    };
    PreparedAssetChange {
        asset_type: AssetKind::Dashboard,
        asset_id: id.to_string(),
        action,
        base_blob_hash,
        after_blob: blob,
        head_name: if action == ChangeAction::Delete {
            None
        } else {
            Some(title.to_string())
        },
        connector_id: None,
    }
}

async fn setup_store(dir: &TempDir) -> SqliteStore {
    let store = SqliteStore::connect(&dir.path().join("calma.db"))
        .await
        .expect("store must open");
    store
        .create_user(&User {
            id: "u1".to_string(),
            email: "editor@example.com".to_string(),
            name: "Editor".to_string(),
            password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$hash".to_string(),
            role: UserRole::Editor,
            disabled: false,
            created_at: T0.to_string(),
            updated_at: T0.to_string(),
        })
        .await
        .unwrap();
    for conn_id in ["conn-1", "conn-2"] {
        store
            .create_connector(&ConnectorRecord {
                id: conn_id.to_string(),
                name: format!("Connector {conn_id}"),
                connector_type: "postgres".to_string(),
                host: Some("127.0.0.1".to_string()),
                port: Some(5432),
                database_name: Some("analytics".to_string()),
                schema_name: Some("public".to_string()),
                username: Some("calma".to_string()),
                password_ciphertext: None,
                password_nonce: None,
                key_id: None,
                tls: false,
                status: "connected".to_string(),
                last_error: None,
                last_tested_at: Some(T0.to_string()),
                created_by: "u1".to_string(),
                created_at: T0.to_string(),
                updated_at: T0.to_string(),
            })
            .await
            .unwrap();
    }
    store
}

#[tokio::test]
async fn initial_main_branch_and_first_commit_populates_trees_blobs_and_head() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    assert_eq!(store.get_branch_head("main").await.unwrap(), None);
    assert_eq!(
        compute_tree_content_hash(&[]),
        sha256_hex(""),
        "empty tree hash must be sha256(\"\")"
    );

    let ds = dataset_change(
        "ds-1",
        "Orders",
        "conn-1",
        "SELECT id, amount FROM orders",
        ChangeAction::Create,
        None,
    );
    let m = metric_change(
        "m-1",
        "Revenue",
        "ds-1",
        "SUM(amount)",
        ChangeAction::Create,
        None,
    );
    let ch = chart_change(
        "ch-1",
        "Revenue Bar",
        "ds-1",
        "m-1",
        "bar",
        ChangeAction::Create,
        None,
    );
    let dash = dashboard_change("d-1", "Executive", &["ch-1"], ChangeAction::Create, None);

    let expected_entries = vec![
        TreeEntry {
            asset_type: AssetKind::Dataset,
            asset_id: "ds-1".to_string(),
            blob_hash: ds.after_blob.as_ref().unwrap().hash.clone(),
        },
        TreeEntry {
            asset_type: AssetKind::Metric,
            asset_id: "m-1".to_string(),
            blob_hash: m.after_blob.as_ref().unwrap().hash.clone(),
        },
        TreeEntry {
            asset_type: AssetKind::Chart,
            asset_id: "ch-1".to_string(),
            blob_hash: ch.after_blob.as_ref().unwrap().hash.clone(),
        },
        TreeEntry {
            asset_type: AssetKind::Dashboard,
            asset_id: "d-1".to_string(),
            blob_hash: dash.after_blob.as_ref().unwrap().hash.clone(),
        },
    ];
    let expected_hash = compute_tree_content_hash(&expected_entries);

    let c1 = store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c1".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: None,
            author_id: "u1".to_string(),
            message: "initial workspace".to_string(),
            created_at: T0.to_string(),
            changes: vec![ds, m, ch, dash],
        })
        .await
        .expect("first commit must succeed");

    assert_eq!(c1.id, "c1");
    assert_eq!(c1.branch, "main");
    assert_eq!(c1.parent_commit_id, None);
    assert_eq!(c1.author_email, "editor@example.com");
    assert_eq!(c1.content_hash, expected_hash);
    assert_eq!(c1.changed_assets.len(), 4);

    assert_eq!(
        store.get_branch_head("main").await.unwrap(),
        Some("c1".to_string())
    );
    assert_eq!(store.list_commit_tree("c1").await.unwrap().len(), 4);
    assert_eq!(store.get_commit_blobs("c1").await.unwrap().len(), 4);
    assert_eq!(store.list_head_assets().await.unwrap().len(), 4);

    let fetched = store
        .get_head_asset(AssetKind::Dashboard, "d-1")
        .await
        .unwrap()
        .expect("dashboard must exist in HEAD");
    assert_eq!(fetched.name, "Executive");
    assert_eq!(fetched.head_commit_id, "c1");
    assert_eq!(fetched.published_commit_id, None);

    let blob_hashes: Vec<String> = expected_entries
        .iter()
        .map(|e| e.blob_hash.clone())
        .collect();
    assert_eq!(
        store.get_blobs_by_hashes(&blob_hashes).await.unwrap().len(),
        4
    );
}

#[tokio::test]
async fn disjoint_concurrent_commits_fast_forward_and_overlapping_returns_head_moved() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let ds = dataset_change(
        "ds-1",
        "Orders",
        "conn-1",
        "SELECT id, amount FROM orders",
        ChangeAction::Create,
        None,
    );
    let m = metric_change(
        "m-1",
        "Revenue",
        "ds-1",
        "SUM(amount)",
        ChangeAction::Create,
        None,
    );
    let ch_a = chart_change(
        "chart-a",
        "Chart A",
        "ds-1",
        "m-1",
        "bar",
        ChangeAction::Create,
        None,
    );
    let ch_b = chart_change(
        "chart-b",
        "Chart B",
        "ds-1",
        "m-1",
        "line",
        ChangeAction::Create,
        None,
    );
    let ch_a_hash_c1 = ch_a.after_blob.as_ref().unwrap().hash.clone();
    let ch_b_hash_c1 = ch_b.after_blob.as_ref().unwrap().hash.clone();

    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c1".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: None,
            author_id: "u1".to_string(),
            message: "seed".to_string(),
            created_at: T0.to_string(),
            changes: vec![ds, m, ch_a, ch_b],
        })
        .await
        .unwrap();

    // Caller A updates chart-a starting from C1 -> C2.
    let c2 = store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c2".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c1".to_string()),
            author_id: "u1".to_string(),
            message: "update chart-a".to_string(),
            created_at: T1.to_string(),
            changes: vec![chart_change(
                "chart-a",
                "Chart A v2",
                "ds-1",
                "m-1",
                "area",
                ChangeAction::Update,
                Some(ch_a_hash_c1.clone()),
            )],
        })
        .await
        .unwrap();
    assert_eq!(c2.parent_commit_id, Some("c1".to_string()));

    // Caller B still has stale expected_parent_commit_id = C1, touches disjoint chart-b -> fast-forwards to C3!
    let c3 = store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c3".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c1".to_string()),
            author_id: "u1".to_string(),
            message: "update chart-b".to_string(),
            created_at: T2.to_string(),
            changes: vec![chart_change(
                "chart-b",
                "Chart B v2",
                "ds-1",
                "m-1",
                "pie",
                ChangeAction::Update,
                Some(ch_b_hash_c1),
            )],
        })
        .await
        .unwrap();
    assert_eq!(
        c3.parent_commit_id,
        Some("c2".to_string()),
        "disjoint commit must fast-forward onto current HEAD c2"
    );
    assert_eq!(store.list_commit_tree("c3").await.unwrap().len(), 4);

    // Caller C also starts from C1 and edits chart-a with stale base_blob_hash -> 409 HEAD_MOVED.
    let err = store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c4-conflict".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c1".to_string()),
            author_id: "u1".to_string(),
            message: "conflicting update chart-a".to_string(),
            created_at: T3.to_string(),
            changes: vec![chart_change(
                "chart-a",
                "Chart A conflict",
                "ds-1",
                "m-1",
                "scatter",
                ChangeAction::Update,
                Some(ch_a_hash_c1),
            )],
        })
        .await
        .expect_err("overlapping stale edit must fail");

    assert_eq!(err.status, 409);
    assert_eq!(err.code, ErrorCode::HeadMoved);
    let details = err.details.expect("HEAD_MOVED must include details");
    assert_eq!(details["headCommitId"], serde_json::json!("c3"));
    assert_eq!(
        details["conflictingAssetIds"],
        serde_json::json!(["chart-a"])
    );
    assert_eq!(
        store.get_branch_head("main").await.unwrap(),
        Some("c3".to_string())
    );
}

#[tokio::test]
async fn delete_preserves_blobs_blocks_published_dashboard_delete_and_preserves_pin_on_rename() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    let ds = dataset_change(
        "ds-1",
        "Orders",
        "conn-1",
        "SELECT id, amount FROM orders",
        ChangeAction::Create,
        None,
    );
    let m = metric_change(
        "m-1",
        "Revenue",
        "ds-1",
        "SUM(amount)",
        ChangeAction::Create,
        None,
    );
    let ch = chart_change(
        "ch-1",
        "Revenue Bar",
        "ds-1",
        "m-1",
        "bar",
        ChangeAction::Create,
        None,
    );
    let dash = dashboard_change("d-1", "Published v1", &["ch-1"], ChangeAction::Create, None);
    let ch_hash_c1 = ch.after_blob.as_ref().unwrap().hash.clone();
    let dash_hash_c1 = dash.after_blob.as_ref().unwrap().hash.clone();

    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c1".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: None,
            author_id: "u1".to_string(),
            message: "seed".to_string(),
            created_at: T0.to_string(),
            changes: vec![ds, m, ch, dash],
        })
        .await
        .unwrap();

    // Pin dashboard d-1 to c1.
    let pinned = store
        .set_dashboard_published_commit("d-1", Some("c1"), T1)
        .await
        .unwrap()
        .expect("dashboard must exist");
    assert_eq!(pinned.published_commit_id, Some("c1".to_string()));

    // Updating d-1 in HEAD preserves published_commit_id = c1 and does NOT leak HEAD title to viewer list.
    let dash_rename = dashboard_change(
        "d-1",
        "Draft Rename v2",
        &["ch-1"],
        ChangeAction::Update,
        Some(dash_hash_c1),
    );
    let dash_hash_c2 = dash_rename.after_blob.as_ref().unwrap().hash.clone();
    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c2".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c1".to_string()),
            author_id: "u1".to_string(),
            message: "rename dashboard in draft".to_string(),
            created_at: T2.to_string(),
            changes: vec![dash_rename],
        })
        .await
        .unwrap();

    let head_dash = store
        .get_head_asset(AssetKind::Dashboard, "d-1")
        .await
        .unwrap()
        .unwrap();
    assert_eq!(head_dash.name, "Draft Rename v2");
    assert_eq!(head_dash.published_commit_id, Some("c1".to_string()));

    let pub_summaries = store.list_published_dashboards().await.unwrap();
    assert_eq!(pub_summaries.len(), 1);
    assert_eq!(
        pub_summaries[0].name, "Published v1",
        "viewer summary must read title from pinned commit blob, not HEAD"
    );
    let pub_rows = store.list_published_dashboard_rows().await.unwrap();
    assert_eq!(pub_rows.len(), 1);
    assert_eq!(pub_rows[0].name, "Published v1");

    // Attempting to delete a published dashboard must return 409 Conflict.
    let del_err = store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c3-del-pub".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c2".to_string()),
            author_id: "u1".to_string(),
            message: "try delete published".to_string(),
            created_at: T3.to_string(),
            changes: vec![dashboard_change(
                "d-1",
                "",
                &[],
                ChangeAction::Delete,
                Some(dash_hash_c2.clone()),
            )],
        })
        .await
        .expect_err("deleting published dashboard must fail");
    assert_eq!(del_err.status, 409);
    assert_eq!(del_err.code, ErrorCode::Conflict);

    // Deleting ch-1 removes it from HEAD & c4's tree, while c1's tree & blob remain intact.
    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c4".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c2".to_string()),
            author_id: "u1".to_string(),
            message: "delete chart".to_string(),
            created_at: T4.to_string(),
            changes: vec![chart_change(
                "ch-1",
                "",
                "",
                "",
                "",
                ChangeAction::Delete,
                Some(ch_hash_c1),
            )],
        })
        .await
        .unwrap();

    assert!(store
        .get_head_asset(AssetKind::Chart, "ch-1")
        .await
        .unwrap()
        .is_none());
    let c4_tree = store.list_commit_tree("c4").await.unwrap();
    assert!(!c4_tree.iter().any(|e| e.asset_id == "ch-1"));

    let c1_blobs = store.get_commit_blobs("c1").await.unwrap();
    assert!(
        c1_blobs
            .iter()
            .any(|(entry, json)| entry.asset_id == "ch-1" && json.contains("Revenue Bar")),
        "c1 blob must survive deletion in c4"
    );

    // Unpublish allows delete.
    store
        .set_dashboard_published_commit("d-1", None, T4)
        .await
        .unwrap();
    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c5".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: Some("c4".to_string()),
            author_id: "u1".to_string(),
            message: "delete unpublished dashboard".to_string(),
            created_at: T4.to_string(),
            changes: vec![dashboard_change(
                "d-1",
                "",
                &[],
                ChangeAction::Delete,
                Some(dash_hash_c2),
            )],
        })
        .await
        .unwrap();
    assert!(store
        .get_head_asset(AssetKind::Dashboard, "d-1")
        .await
        .unwrap()
        .is_none());
}

#[tokio::test]
async fn same_millisecond_cursor_pagination_history_order_and_connector_refs() {
    let dir = TempDir::new().unwrap();
    let store = setup_store(&dir).await;

    // Seed c1..c5 all at the EXACT same millisecond timestamp T0.
    let ds1 = dataset_change(
        "ds-1",
        "Orders",
        "conn-1",
        "SELECT 1",
        ChangeAction::Create,
        None,
    );
    let ds1_hash_c1 = ds1.after_blob.as_ref().unwrap().hash.clone();
    let dash = dashboard_change("d-1", "Ops", &[], ChangeAction::Create, None);

    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: "c1".to_string(),
            branch: "main".to_string(),
            expected_parent_commit_id: None,
            author_id: "u1".to_string(),
            message: "commit 1".to_string(),
            created_at: T0.to_string(),
            changes: vec![ds1, dash],
        })
        .await
        .unwrap();

    // Publish d-1 at c1 where ds-1 references conn-1.
    store
        .set_dashboard_published_commit("d-1", Some("c1"), T0)
        .await
        .unwrap();

    let mut prev_hash = ds1_hash_c1;
    let mut prev_commit = "c1".to_string();
    for i in 2..=5 {
        let cid = format!("c{i}");
        // Repoint ds-1 to conn-2 on c2 so HEAD uses conn-2 while published c1 still uses conn-1.
        let ch = dataset_change(
            "ds-1",
            &format!("Orders v{i}"),
            "conn-2",
            &format!("SELECT {i}"),
            ChangeAction::Update,
            Some(prev_hash),
        );
        prev_hash = ch.after_blob.as_ref().unwrap().hash.clone();
        store
            .append_workspace_commit(&NewWorkspaceCommit {
                id: cid.clone(),
                branch: "main".to_string(),
                expected_parent_commit_id: Some(prev_commit),
                author_id: "u1".to_string(),
                message: format!("commit {i}"),
                created_at: T0.to_string(),
                changes: vec![ch],
            })
            .await
            .unwrap();
        prev_commit = cid;
    }

    // Deterministic cursor pagination despite identical timestamps.
    let page1 = store.list_workspace_commits("main", 2, None).await.unwrap();
    let page1_ids: Vec<_> = page1.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(page1_ids, vec!["c5", "c4"]);

    let page2 = store
        .list_workspace_commits("main", 2, Some(&page1[1].id))
        .await
        .unwrap();
    let page2_ids: Vec<_> = page2.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(page2_ids, vec!["c3", "c2"]);

    let page3 = store
        .list_workspace_commits("main", 2, Some(&page2[1].id))
        .await
        .unwrap();
    let page3_ids: Vec<_> = page3.iter().map(|c| c.id.as_str()).collect();
    assert_eq!(page3_ids, vec!["c1"]);

    // Newest-to-oldest asset change history, with optional up_to_commit_id.
    let full_hist = store
        .list_asset_change_history(AssetKind::Dataset, "ds-1", None)
        .await
        .unwrap();
    let hist_commits: Vec<_> = full_hist.iter().map(|h| h.commit_id.as_str()).collect();
    assert_eq!(hist_commits, vec!["c5", "c4", "c3", "c2", "c1"]);
    assert_eq!(full_hist[4].action, ChangeAction::Create);
    assert!(full_hist[4].before_canonical_json.is_none());
    assert!(full_hist[0].before_canonical_json.is_some());
    assert!(full_hist[0].after_canonical_json.is_some());

    let bounded_hist = store
        .list_asset_change_history(AssetKind::Dataset, "ds-1", Some("c3"))
        .await
        .unwrap();
    let bounded_commits: Vec<_> = bounded_hist.iter().map(|h| h.commit_id.as_str()).collect();
    assert_eq!(bounded_commits, vec!["c3", "c2", "c1"]);

    // Connector refs cover BOTH HEAD datasets (conn-2) AND published dashboard commit trees (conn-1).
    let refs_conn1 = store
        .list_datasets_referencing_connector("conn-1")
        .await
        .unwrap();
    assert_eq!(
        refs_conn1,
        vec!["ds-1".to_string()],
        "conn-1 is still referenced by ds-1 inside published dashboard d-1 pinned to c1"
    );
    let refs_conn2 = store
        .list_datasets_referencing_connector("conn-2")
        .await
        .unwrap();
    assert_eq!(
        refs_conn2,
        vec!["ds-1".to_string()],
        "conn-2 is referenced by ds-1 at HEAD"
    );

    // Once d-1 is unpublished, conn-1 is no longer referenced anywhere live or published.
    store
        .set_dashboard_published_commit("d-1", None, T1)
        .await
        .unwrap();
    assert!(store
        .list_datasets_referencing_connector("conn-1")
        .await
        .unwrap()
        .is_empty());
}
