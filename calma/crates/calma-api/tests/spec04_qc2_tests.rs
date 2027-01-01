//! Calma Spec 04 QC-2 — query history and saved queries over the real API.
//!
//! Exercises `AC-10`, `AC-11`, `AC-12`, `FR-13`–`FR-19`, `OD-2`–`OD-5`, and
//! `NFR-6` against a real SQLite WAL store and a real CSV/DataFusion connector.

mod common;

use std::time::Duration;

use axum::body::Body;
use axum::http::{header, Request, StatusCode};
use calma_store::{AuditRepo, QueryConsoleRepo, QueryHistoryEntry, SqliteStore};
use common::{id_of, Caller, TestApp};
use serde_json::{json, Value};
use tower::ServiceExt;

const NULL: Value = Value::Null;

async fn upload_csv_connector(app: &TestApp, who: &Caller) -> (String, String) {
    let boundary = "calma-qc2-boundary";
    let csv = "id,label\n1,alpha\n2,beta\n";
    let body = format!(
        "--{boundary}\r\n\
         Content-Disposition: form-data; name=\"name\"\r\n\r\n\
         QC2 CSV\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"tableName\"\r\n\r\n\
         items\r\n\
         --{boundary}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"items.csv\"\r\n\
         Content-Type: text/csv\r\n\r\n\
         {csv}\r\n\
         --{boundary}--\r\n"
    );
    let req = Request::builder()
        .method("POST")
        .uri("/api/v1/connectors/upload")
        .header(header::ORIGIN, common::ORIGIN)
        .header(header::COOKIE, &who.cookie)
        .header(
            header::CONTENT_TYPE,
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(body))
        .expect("upload request");
    let res = app.router.clone().oneshot(req).await.expect("upload resp");
    let status = res.status();
    let bytes = axum::body::to_bytes(res.into_body(), 1024 * 1024)
        .await
        .expect("body");
    assert_eq!(
        status,
        StatusCode::CREATED,
        "upload failed: {}",
        String::from_utf8_lossy(&bytes)
    );
    let json: Value = serde_json::from_slice(&bytes).expect("json");
    let conn_id = json["id"].as_str().expect("conn id").to_string();
    let table_name = json["tables"][0]["name"]
        .as_str()
        .expect("table")
        .to_lowercase();
    (conn_id, table_name)
}

async fn wait_for_history(app: &TestApp, who: &Caller, expected_min: usize) -> Value {
    for _ in 0..50 {
        let page = app
            .call("GET", "/api/v1/query/history?limit=50", &who.cookie, NULL)
            .await
            .expect(StatusCode::OK);
        if page["items"].as_array().map(|a| a.len()).unwrap_or(0) >= expected_min {
            return page;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {expected_min} history entries");
}

async fn open_store(app: &TestApp) -> SqliteStore {
    SqliteStore::connect(&app.dir.path().join("calma.db"))
        .await
        .expect("store")
}

#[tokio::test]
async fn ac_10_history_records_success_rejected_and_failed_without_rows() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let (conn_id, table) = upload_csv_connector(&app, &admin).await;

    // 1. Success
    let ok_sql = format!("SELECT id, label FROM {table} ORDER BY id LIMIT 1");
    let ok_resp = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &admin.cookie,
            json!({ "connectorId": conn_id, "sql": ok_sql }),
        )
        .await
        .expect(StatusCode::OK);
    assert_eq!(ok_resp["rowCount"], 1);

    // 2. Guard-rejected
    let bad_sql = format!("DROP TABLE {table}");
    let _ = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &admin.cookie,
            json!({ "connectorId": conn_id, "sql": bad_sql }),
        )
        .await
        .expect(StatusCode::BAD_REQUEST);

    // 3. Engine failure
    let fail_sql = format!("SELECT does_not_exist FROM {table}");
    let fail_resp = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &admin.cookie,
            json!({ "connectorId": conn_id, "sql": fail_sql }),
        )
        .await;
    assert!(
        fail_resp.status.is_client_error() || fail_resp.status.is_server_error(),
        "expected failure status, got {}",
        fail_resp.status
    );

    // 4. Nonexistent connector -> 404, no history entry recorded (`FR-13`).
    let _ = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &admin.cookie,
            json!({ "connectorId": "missing-conn", "sql": "SELECT 1" }),
        )
        .await
        .expect(StatusCode::NOT_FOUND);

    let page = wait_for_history(&app, &admin, 3).await;
    let items = page["items"].as_array().expect("items");
    assert_eq!(items.len(), 3);

    let statuses: Vec<&str> = items
        .iter()
        .map(|i| i["status"].as_str().unwrap())
        .collect();
    assert!(statuses.contains(&"success"), "{statuses:?}");
    assert!(statuses.contains(&"rejected"), "{statuses:?}");
    assert!(statuses.contains(&"failed"), "{statuses:?}");

    let ok_entry = items.iter().find(|i| i["status"] == "success").unwrap();
    assert_eq!(ok_entry["rowCount"], 1);
    assert_eq!(ok_entry["truncated"], false);
    assert!(ok_entry.get("rows").is_none(), "rows must never be stored");
    assert_eq!(ok_entry["sql"], ok_sql);

    let rej_entry = items.iter().find(|i| i["status"] == "rejected").unwrap();
    assert_eq!(rej_entry["errorCode"], "QUERY_NOT_READ_ONLY");
    assert!(rej_entry["rowCount"].is_null());

    let fail_entry = items.iter().find(|i| i["status"] == "failed").unwrap();
    assert!(
        fail_entry["errorCode"]
            .as_str()
            .is_some_and(|c| !c.is_empty()),
        "failed entry must record errorCode: {fail_entry}"
    );

    // Filtering by status and connectorId works.
    let only_rej = app
        .call(
            "GET",
            &format!("/api/v1/query/history?connectorId={conn_id}&status=rejected"),
            &admin.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    assert_eq!(only_rej["items"].as_array().unwrap().len(), 1);
}

#[tokio::test]
async fn ac_11_history_visibility_viewer_403_pagination_and_retention() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let editor_a = app.user(&admin, "alice", "editor").await;
    let editor_b = app.user(&admin, "bob", "editor").await;
    let viewer = app.user(&admin, "vera", "viewer").await;
    let (conn_id, table) = upload_csv_connector(&app, &admin).await;

    // Viewer is refused on every QC-2 endpoint (`FR-16`, API Contracts).
    for (method, path) in [
        ("GET", "/api/v1/query/history"),
        ("GET", "/api/v1/saved-queries"),
        ("POST", "/api/v1/saved-queries"),
        ("PUT", "/api/v1/saved-queries/missing"),
        ("DELETE", "/api/v1/saved-queries/missing"),
    ] {
        let _ = app
            .call(method, path, &viewer.cookie, json!({}))
            .await
            .expect(StatusCode::FORBIDDEN);
    }

    for (who, sql) in [
        (&editor_a, format!("SELECT 1 AS a FROM {table}")),
        (&editor_a, format!("SELECT 2 AS a FROM {table}")),
        (&editor_b, format!("SELECT 3 AS b FROM {table}")),
    ] {
        let _ = app
            .call(
                "POST",
                "/api/v1/query/execute",
                &who.cookie,
                json!({ "connectorId": conn_id, "sql": sql }),
            )
            .await
            .expect(StatusCode::OK);
    }

    let a_page = wait_for_history(&app, &editor_a, 2).await;
    let b_page = wait_for_history(&app, &editor_b, 1).await;
    assert_eq!(a_page["items"].as_array().unwrap().len(), 2);
    assert_eq!(b_page["items"].as_array().unwrap().len(), 1);
    assert!(a_page["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["userId"] == editor_a.id));

    let admin_page = wait_for_history(&app, &admin, 3).await;
    assert_eq!(admin_page["items"].as_array().unwrap().len(), 3);

    // Cursor pagination with limit=1 walks all 3 entries without overlap and ends with null.
    let p1 = app
        .call("GET", "/api/v1/query/history?limit=1", &admin.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    let c1 = p1["nextCursor"].as_str().expect("cursor 1");
    let p2 = app
        .call(
            "GET",
            &format!(
                "/api/v1/query/history?limit=1&cursor={}",
                c1.replace('|', "%7C")
            ),
            &admin.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    let c2 = p2["nextCursor"].as_str().expect("cursor 2");
    let p3 = app
        .call(
            "GET",
            &format!(
                "/api/v1/query/history?limit=1&cursor={}",
                c2.replace('|', "%7C")
            ),
            &admin.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    assert!(p3["nextCursor"].is_null(), "last page must end cursor");
    let seen_ids = [
        p1["items"][0]["id"].as_str().unwrap(),
        p2["items"][0]["id"].as_str().unwrap(),
        p3["items"][0]["id"].as_str().unwrap(),
    ];
    assert_ne!(seen_ids[0], seen_ids[1]);
    assert_ne!(seen_ids[1], seen_ids[2]);
    assert_ne!(seen_ids[0], seen_ids[2]);

    // Empty `?limit=` uses default; invalid params return JSON 400 VALIDATION_ERROR (`S6`).
    let _ = app
        .call("GET", "/api/v1/query/history?limit=", &admin.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    for bad_query in [
        "limit=abc",
        "limit=0",
        "limit=201",
        "status=unknown",
        "cursor=not-a-cursor",
    ] {
        let err = app
            .call(
                "GET",
                &format!("/api/v1/query/history?{bad_query}"),
                &admin.cookie,
                NULL,
            )
            .await
            .expect(StatusCode::BAD_REQUEST);
        assert_eq!(
            err["error"]["code"], "VALIDATION_ERROR",
            "{bad_query}: {err}"
        );
    }

    // Editor A supplying Editor B's cursor still sees only A's own rows (`OD-3`).
    let b_cursor = format!(
        "{}|{}",
        b_page["items"][0]["startedAt"].as_str().unwrap(),
        b_page["items"][0]["id"].as_str().unwrap()
    );
    let a_with_b_cursor = app
        .call(
            "GET",
            &format!(
                "/api/v1/query/history?cursor={}",
                b_cursor.replace('|', "%7C")
            ),
            &editor_a.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    assert!(a_with_b_cursor["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["userId"] == editor_a.id));

    // Retention (`OD-2`, `S1`): list_query_history hides >90-day rows even without calling prune.
    let store = open_store(&app).await;
    sqlx::query(
        "INSERT INTO query_history
             (id, user_id, connector_id, sql, status, error_code, elapsed_ms, row_count, truncated, started_at)
         VALUES ('direct-old-91d', ?1, ?2, 'SELECT 99', 'success', NULL, 1, 1, 0, '2020-01-01T00:00:00.000Z')",
    )
    .bind(&editor_a.id)
    .bind(&conn_id)
    .execute(store.pool())
    .await
    .expect("seed old");
    let filtered_old = app
        .call(
            "GET",
            "/api/v1/query/history?limit=50",
            &editor_a.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    assert!(
        !filtered_old["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "direct-old-91d"),
        "list_query_history must hide >90-day entries even before prune runs"
    );
    let old_entry = QueryHistoryEntry {
        id: "old-91d".to_string(),
        user_id: editor_a.id.clone(),
        connector_id: Some(conn_id.clone()),
        sql: "SELECT 'expired'".to_string(),
        status: "success".to_string(),
        error_code: None,
        elapsed_ms: 1,
        row_count: Some(1),
        truncated: false,
        started_at: "2020-01-01T00:00:00.000Z".to_string(),
    };
    store
        .record_query_history(&old_entry)
        .await
        .expect("insert");
    let after_old = app
        .call(
            "GET",
            "/api/v1/query/history?limit=50",
            &editor_a.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::OK);
    assert!(
        !after_old["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|i| i["id"] == "old-91d"),
        "entry older than 90 days must be pruned"
    );

    // Seed 1,005 rows directly and verify prune caps at 1,000 for editor_b.
    let now = chrono::Utc::now();
    for i in 0..1_005 {
        let ts = (now - chrono::Duration::seconds(1_005 - i))
            .to_rfc3339_opts(chrono::SecondsFormat::Millis, true);
        sqlx::query(
            "INSERT INTO query_history
                 (id, user_id, connector_id, sql, status, error_code, elapsed_ms, row_count, truncated, started_at)
             VALUES (?1, ?2, ?3, 'SELECT 1', 'success', NULL, 1, 1, 0, ?4)",
        )
        .bind(format!("cap-{i:04}"))
        .bind(&editor_b.id)
        .bind(&conn_id)
        .bind(ts)
        .execute(store.pool())
        .await
        .expect("seed");
    }
    store
        .prune_query_history(&now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true))
        .await
        .expect("prune");
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM query_history WHERE user_id = ?")
        .bind(&editor_b.id)
        .fetch_one(store.pool())
        .await
        .expect("count");
    assert_eq!(count, 1_000);
}

#[tokio::test]
async fn ac_12_saved_queries_ownership_versioning_audit_and_connector_delete() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let editor_a = app.user(&admin, "alice", "editor").await;
    let editor_b = app.user(&admin, "bob", "editor").await;
    let (conn_id, table) = upload_csv_connector(&app, &admin).await;

    let secret_sql = format!("SELECT 'sensitive_literal_xyz' AS s FROM {table}");
    let created = app
        .call(
            "POST",
            "/api/v1/saved-queries",
            &editor_a.cookie,
            json!({
                "name": "Daily Orders",
                "description": "Checks orders",
                "connectorId": conn_id,
                "sql": secret_sql,
            }),
        )
        .await
        .expect(StatusCode::CREATED);
    let qid = id_of(&created);
    assert_eq!(created["version"], 1);
    assert_eq!(created["ownerId"], editor_a.id);

    // Duplicate name rejected with 409.
    let _ = app
        .call(
            "POST",
            "/api/v1/saved-queries",
            &editor_b.cookie,
            json!({
                "name": "Daily Orders",
                "description": "",
                "connectorId": conn_id,
                "sql": "SELECT 1",
            }),
        )
        .await
        .expect(StatusCode::CONFLICT);

    // Editor B can read and list it, but cannot update or delete it (`OD-5`).
    let list_b = app
        .call("GET", "/api/v1/saved-queries", &editor_b.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    assert_eq!(list_b.as_array().unwrap().len(), 1);
    assert_eq!(list_b[0]["id"], qid);

    let _ = app
        .call(
            "PUT",
            &format!("/api/v1/saved-queries/{qid}"),
            &editor_b.cookie,
            json!({
                "name": "Hijacked",
                "description": "",
                "connectorId": conn_id,
                "sql": "SELECT 2",
                "version": 1,
            }),
        )
        .await
        .expect(StatusCode::FORBIDDEN);
    let _ = app
        .call(
            "DELETE",
            &format!("/api/v1/saved-queries/{qid}"),
            &editor_b.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::FORBIDDEN);

    // Owner updates with matching version -> version increments to 2.
    let updated_sql = format!("SELECT 'updated_literal_abc' AS s FROM {table}");
    let updated = app
        .call(
            "PUT",
            &format!("/api/v1/saved-queries/{qid}"),
            &editor_a.cookie,
            json!({
                "name": "Daily Orders v2",
                "description": "Updated",
                "connectorId": conn_id,
                "sql": updated_sql,
                "version": 1,
            }),
        )
        .await
        .expect(StatusCode::OK);
    assert_eq!(updated["version"], 2);

    // Stale version -> 409 (`FR-18`).
    let _ = app
        .call(
            "PUT",
            &format!("/api/v1/saved-queries/{qid}"),
            &editor_a.cookie,
            json!({
                "name": "Stale",
                "description": "",
                "connectorId": conn_id,
                "sql": "SELECT 3",
                "version": 1,
            }),
        )
        .await
        .expect(StatusCode::CONFLICT);

    // Validation boundaries (`API Contracts`, `C5`): whitespace-padded >100k SQL, 121-char name,
    // >2,000-char description, version < 1, missing/deleted targets.
    let padded_over_limit = format!("{}SELECT 1", " ".repeat(100_000));
    for (method, path, payload) in [
        (
            "POST",
            "/api/v1/saved-queries".to_string(),
            json!({ "name": "Too long sql", "description": "", "connectorId": conn_id, "sql": padded_over_limit }),
        ),
        (
            "POST",
            "/api/v1/saved-queries".to_string(),
            json!({ "name": "x".repeat(121), "description": "", "connectorId": conn_id, "sql": "SELECT 1" }),
        ),
        (
            "POST",
            "/api/v1/saved-queries".to_string(),
            json!({ "name": "Too long desc", "description": "d".repeat(2_001), "connectorId": conn_id, "sql": "SELECT 1" }),
        ),
        (
            "PUT",
            format!("/api/v1/saved-queries/{qid}"),
            json!({ "name": "Bad version", "description": "", "connectorId": conn_id, "sql": "SELECT 1", "version": 0 }),
        ),
    ] {
        let _ = app
            .call(method, &path, &editor_a.cookie, payload)
            .await
            .expect(StatusCode::BAD_REQUEST);
    }
    let _ = app
        .call(
            "PUT",
            "/api/v1/saved-queries/does-not-exist",
            &editor_a.cookie,
            json!({ "name": "Missing", "description": "", "connectorId": conn_id, "sql": "SELECT 1", "version": 1 }),
        )
        .await
        .expect(StatusCode::NOT_FOUND);
    let _ = app
        .call(
            "DELETE",
            "/api/v1/saved-queries/does-not-exist",
            &editor_a.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::NOT_FOUND);

    // Editor B runs Editor A's saved query through `/query/execute` under B's own role (`NFR-1`, `AC-12`).
    let conns = app
        .call("GET", "/api/v1/connectors", &admin.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    let conn_obj = conns
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["id"] == conn_id)
        .unwrap();
    let table_id = conn_obj["tables"][0]["id"].as_str().unwrap();
    let _ = app
        .call(
            "PATCH",
            &format!("/api/v1/connectors/{conn_id}/tables/{table_id}"),
            &admin.cookie,
            json!({ "isQueryable": false }),
        )
        .await
        .expect(StatusCode::OK);
    let _ = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &editor_b.cookie,
            json!({ "connectorId": conn_id, "sql": updated_sql }),
        )
        .await
        .expect(StatusCode::FORBIDDEN);
    let _ = app
        .call(
            "PATCH",
            &format!("/api/v1/connectors/{conn_id}/tables/{table_id}"),
            &admin.cookie,
            json!({ "isQueryable": true }),
        )
        .await
        .expect(StatusCode::OK);

    // Run a query so history references this connector too.
    let _ = app
        .call(
            "POST",
            "/api/v1/query/execute",
            &editor_a.cookie,
            json!({ "connectorId": conn_id, "sql": updated_sql }),
        )
        .await
        .expect(StatusCode::OK);
    let _ = wait_for_history(&app, &editor_a, 1).await;

    // Soft-deleting the connector keeps both saved query and history with connectorId = null (`FR-19`).
    let _ = app
        .call(
            "DELETE",
            &format!("/api/v1/connectors/{conn_id}"),
            &admin.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::NO_CONTENT);

    // Race guard (`C4`): a late history write for the soft-deleted connector stores connector_id = NULL.
    let store = open_store(&app).await;
    let late_entry = QueryHistoryEntry {
        id: "late-after-delete".to_string(),
        user_id: editor_a.id.clone(),
        connector_id: Some(conn_id.clone()),
        sql: "SELECT 'late'".to_string(),
        status: "abandoned".to_string(),
        error_code: None,
        elapsed_ms: 5,
        row_count: None,
        truncated: false,
        started_at: chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
    };
    store
        .record_query_history(&late_entry)
        .await
        .expect("record late");
    let late_conn: Option<String> =
        sqlx::query_scalar("SELECT connector_id FROM query_history WHERE id = 'late-after-delete'")
            .fetch_one(store.pool())
            .await
            .expect("late row");
    assert!(
        late_conn.is_none(),
        "deleted connector must be recorded as NULL"
    );

    let saved_after = app
        .call("GET", "/api/v1/saved-queries", &editor_a.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    assert_eq!(saved_after.as_array().unwrap().len(), 1);
    assert!(saved_after[0]["connectorId"].is_null());

    let hist_after = app
        .call("GET", "/api/v1/query/history", &editor_a.cookie, NULL)
        .await
        .expect(StatusCode::OK);
    assert!(hist_after["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|i| i["connectorId"].is_null()));

    // Admin can delete editor A's saved query (`OD-5`).
    let _ = app
        .call(
            "DELETE",
            &format!("/api/v1/saved-queries/{qid}"),
            &admin.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::NO_CONTENT);

    // Audit events exist for create/update/delete and NEVER contain SQL text (`FR-19`, `NFR-6`).
    let events = store.list_audit_events(Some(50)).await.expect("audit");
    let actions: Vec<&str> = events.iter().map(|e| e.action.as_str()).collect();
    assert!(actions.contains(&"saved_query.create"), "{actions:?}");
    assert!(actions.contains(&"saved_query.update"), "{actions:?}");
    assert!(actions.contains(&"saved_query.delete"), "{actions:?}");
    for e in &events {
        let details = e.details_json.as_deref().unwrap_or("");
        assert!(!details.contains("sensitive_literal_xyz"), "{details}");
        assert!(!details.contains("updated_literal_abc"), "{details}");
    }
}
