//! Calma Spec 02 M3a — the lineage graph and the impact analysis over the API.

mod common;

use axum::http::StatusCode;
use common::{id_of, Caller, TestApp};
use serde_json::{json, Value};

/// The process of `AC-8`: Postgres → sync → ClickHouse → dbt → dataset → metric
/// → chart → dashboard `exec`, which is published.
struct Env {
    app: TestApp,
    admin: Caller,
    source: String,
    warehouse: String,
    pipeline: String,
    project: String,
    commit: String,
}

fn mutation(kind: &str, id: &str, payload: Value) -> Value {
    json!({ "assetType": kind, "assetId": id, "action": "create", "payload": payload })
}

fn dbt_node(kind: &str, name: &str, parents: &[&str]) -> (String, Value) {
    let id = format!("{kind}.shop.{name}");
    let node = json!({
        "unique_id": id, "resource_type": kind, "package_name": "shop", "name": name,
        "schema": "analytics", "alias": name, "config": { "materialized": "table" },
        "columns": {}, "depends_on": { "nodes": parents },
    });
    (id, node)
}

async fn import(app: &TestApp, by: &Caller, project: &str, nodes: Vec<(String, Value)>) {
    let results: Vec<_> = nodes
        .iter()
        .map(|(id, _)| json!({ "unique_id": id, "status": "success", "execution_time": 0.1 }))
        .collect();
    let schema = "https://schemas.getdbt.com/dbt";
    let manifest = json!({
        "metadata": { "dbt_schema_version": format!("{schema}/manifest/v12.json") },
        "sources": { "source.shop.raw.raw_orders": {
            "unique_id": "source.shop.raw.raw_orders", "resource_type": "source",
            "package_name": "shop", "source_name": "raw", "name": "raw_orders",
            "schema": "analytics", "identifier": "raw_orders", "columns": {},
        } },
        "nodes": nodes.into_iter().collect::<serde_json::Map<_, _>>(),
    });
    let results = json!({
        "metadata": { "dbt_schema_version": format!("{schema}/run-results/v6.json") },
        "results": results,
    });
    app.upload(
        &format!("/api/v1/dbt-projects/{project}/artifacts"),
        &by.cookie,
        &[
            ("manifest", "manifest.json", manifest.to_string().as_bytes()),
            (
                "runResults",
                "run_results.json",
                results.to_string().as_bytes(),
            ),
        ],
    )
    .await
    .expect(StatusCode::OK);
}

impl Env {
    async fn new() -> Self {
        let app = TestApp::new().await;
        let admin = app.admin().await;
        let source = app.connector(&admin, "shop", "postgres").await;
        let warehouse = app.connector(&admin, "dwh", "clickhouse").await;
        let mut body = common::pipeline_body("orders_sync", &source, &warehouse);
        body["targetTable"] = json!("raw_orders");
        let pipeline = id_of(
            &app.call("POST", "/api/v1/sync-pipelines", &admin.cookie, body)
                .await
                .expect(StatusCode::CREATED),
        );
        let project = app.dbt_project(&admin, "shop", &warehouse).await;
        import(
            &app,
            &admin,
            &project,
            vec![
                dbt_node("model", "stg_orders", &["source.shop.raw.raw_orders"]),
                dbt_node("model", "fct_sales", &["model.shop.stg_orders"]),
                dbt_node("test", "unique_fct_sales", &["model.shop.fct_sales"]),
            ],
        )
        .await;
        for table in ["raw_orders", "stg_orders"] {
            sqlx::query(
                "INSERT INTO data_source_tables
                     (id, connector_id, schema_name, name, table_type, columns_json, updated_at)
                 VALUES (?, ?, 'analytics', ?, 'table', '[]', '2026-12-25T00:00:00.000Z')",
            )
            .bind(table)
            .bind(&warehouse)
            .bind(table)
            .execute(&app.pool)
            .await
            .unwrap();
        }
        let mut env = Env {
            app,
            admin,
            source,
            warehouse,
            pipeline,
            project,
            commit: String::new(),
        };
        env.commit = env
            .commit(
                Value::Null,
                vec![
                    mutation(
                        "dataset",
                        "ds",
                        json!({ "name": "Sales DS", "connectorId": env.warehouse,
                            "sql": "WITH s AS (SELECT * FROM analytics.fct_sales) SELECT * FROM s" }),
                    ),
                    mutation(
                        "metric",
                        "m",
                        json!({ "name": "Total USD", "datasetId": "ds", "expression": "SUM(amount_usd)" }),
                    ),
                    mutation(
                        "chart",
                        "ch",
                        json!({ "name": "Revenue Bar", "datasetId": "ds", "chartType": "bar",
                            "metricIds": ["m"], "dimensionColumns": ["region"] }),
                    ),
                    mutation(
                        "dashboard",
                        "exec",
                        json!({ "title": "Exec Sales", "filters": [],
                            "layout": [{ "chartId": "ch", "x": 0, "y": 0, "w": 6, "h": 4 }] }),
                    ),
                ],
            )
            .await;
        env.app
            .call(
                "POST",
                "/api/v1/dashboards/exec/publish",
                &env.admin.cookie,
                json!({ "commitId": env.commit }),
            )
            .await
            .expect(StatusCode::OK);
        env
    }

    async fn commit(&self, parent: Value, mutations: Vec<Value>) -> String {
        id_of(
            &self
                .app
                .call(
                    "POST",
                    "/api/v1/commits",
                    &self.admin.cookie,
                    json!({ "parentCommitId": parent, "message": "change", "mutations": mutations }),
                )
                .await
                .expect(StatusCode::CREATED),
        )
    }

    async fn get(&self, path: &str) -> Value {
        self.app
            .call(
                "GET",
                &format!("/api/v1/lineage/{path}"),
                &self.admin.cookie,
                Value::Null,
            )
            .await
            .expect(StatusCode::OK)
    }

    fn table(&self, name: &str) -> String {
        format!("table:{}:analytics.{name}", self.warehouse)
    }

    fn model(&self, name: &str) -> String {
        format!("dbt_model:{}:model.shop.{name}", self.project)
    }
}

fn node<'a>(graph: &'a Value, id: &str) -> &'a Value {
    let nodes = graph["nodes"].as_array().unwrap();
    nodes
        .iter()
        .find(|n| n["id"] == id)
        .unwrap_or_else(|| panic!("{id} is not in {nodes:#?}"))
}

fn has_edge(graph: &Value, from: &str, to: &str, kind: &str) -> bool {
    graph["edges"]
        .as_array()
        .unwrap()
        .iter()
        .any(|e| e["sourceNodeId"] == from && e["targetNodeId"] == to && e["edgeKind"] == kind)
}

fn impacted<'a>(response: &'a Value, id: &str) -> Option<&'a Value> {
    let nodes = response["impacted"].as_array().unwrap();
    nodes.iter().find(|n| n["nodeId"] == id)
}

/// AC-8 (tables) and EC-12.
#[tokio::test]
async fn ac_08_the_graph_links_every_hop_from_source_table_to_dashboard() {
    let env = Env::new().await;
    let graph = env.get("graph").await;
    let orders = format!("table:{}:public.orders", env.source);
    let sync = format!("sync_pipeline:{}", env.pipeline);
    let raw_source = format!("dbt_source:{}:source.shop.raw.raw_orders", env.project);
    for (from, to, kind) in [
        (orders.as_str(), sync.as_str(), "syncs_to"),
        (&sync, &env.table("raw_orders"), "syncs_to"),
        (&env.table("raw_orders"), &raw_source, "binds_table"),
        (&raw_source, &env.model("stg_orders"), "dbt_depends_on"),
        (
            &env.model("stg_orders"),
            &env.model("fct_sales"),
            "dbt_depends_on",
        ),
        (
            &env.model("fct_sales"),
            &env.table("fct_sales"),
            "binds_table",
        ),
        (&env.table("fct_sales"), "dataset:ds", "queries"),
        ("dataset:ds", "metric:m", "aggregates"),
        ("metric:m", "chart:ch", "visualizes"),
        ("chart:ch", "dashboard:exec", "embeds"),
    ] {
        assert!(has_edge(&graph, from, to, kind), "{from} -> {to} ({kind})");
    }

    assert_eq!(node(&graph, &orders)["kind"], "source_table");
    assert_eq!(
        node(&graph, &env.table("raw_orders"))["kind"],
        "warehouse_table"
    );
    assert_eq!(
        node(&graph, &env.table("raw_orders"))["qualifiedName"],
        "dwh.analytics.raw_orders"
    );
    assert_eq!(node(&graph, "dashboard:exec")["isPublished"], true);
    assert_eq!(
        node(&graph, "dataset:ds")["columnLineageStatus"],
        "not_applicable"
    );
    // EC-12: dbt knows the model, the warehouse catalog does not.
    for (id, there) in [
        (env.model("stg_orders"), true),
        (env.model("fct_sales"), false),
        (env.table("fct_sales"), false),
    ] {
        assert_eq!(node(&graph, &id)["materializedInWarehouse"], there, "{id}");
    }
    // The CTE `s` is not a table.
    assert!(!graph.to_string().contains("analytics.s\""));

    let focused = env
        .get("graph?focusNodeId=dataset:ds&direction=downstream&maxDepth=1")
        .await;
    let ids: Vec<_> = focused["nodes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|n| n["id"].clone())
        .collect();
    assert_eq!(ids, ["chart:ch", "dataset:ds", "metric:m"]);
}

/// AC-9 without `column`.
#[tokio::test]
async fn ac_09_impact_finds_a_published_dashboard_whose_draft_dropped_the_chart() {
    let env = Env::new().await;
    let hash: String = sqlx::query_scalar("SELECT blob_hash FROM dashboards WHERE id = 'exec'")
        .fetch_one(&env.app.pool)
        .await
        .unwrap();
    env.commit(
        json!(env.commit),
        vec![
            json!({ "assetType": "dashboard", "assetId": "exec", "action": "update",
            "baseBlobHash": hash,
            "payload": { "title": "Exec Sales", "layout": [], "filters": [] } }),
        ],
    )
    .await;

    let graph = env.get("graph").await;
    assert!(!has_edge(&graph, "chart:ch", "dashboard:exec", "embeds"));

    let stg = env.model("stg_orders");
    let result = env.get(&format!("impact?nodeId={stg}")).await;
    let dashboard = impacted(&result, "dashboard:exec").expect("viewers still see the chart");
    assert_eq!(dashboard["severity"], "critical");
    assert_eq!(dashboard["pinnedCommitId"], env.commit);
    assert_eq!(
        impacted(&result, "chart:ch").unwrap()["severity"],
        "critical"
    );
    assert_eq!(
        impacted(&result, &env.model("fct_sales")).unwrap()["severity"],
        "high"
    );
    let test = format!("dbt_test:{}:test.shop.unique_fct_sales", env.project);
    assert_eq!(impacted(&result, &test).unwrap()["severity"], "info");
    assert_eq!(result["summary"]["criticalPublishedDashboards"], 1);
    assert_eq!(result["truncated"], false);
    assert!(impacted(&result, &env.table("raw_orders")).is_none());

    let upstream = env
        .get("impact?nodeId=dashboard:exec&direction=upstream")
        .await;
    assert!(impacted(&upstream, &stg).is_some());

    let near = env.get(&format!("impact?nodeId={stg}&maxDepth=1")).await;
    assert_eq!(near["truncated"], true);
    assert!(impacted(&near, "dashboard:exec").is_none());
}

#[tokio::test]
async fn ac_13_viewers_are_refused_and_bad_requests_are_rejected() {
    let env = Env::new().await;
    let viewer = env.app.user(&env.admin, "vic", "viewer").await;
    let editor = env.app.user(&env.admin, "eve", "editor").await;
    for path in ["graph", "impact?nodeId=dataset:ds"] {
        let uri = format!("/api/v1/lineage/{path}");
        for (cookie, status) in [
            (viewer.cookie.as_str(), StatusCode::FORBIDDEN),
            ("", StatusCode::UNAUTHORIZED),
            (&editor.cookie, StatusCode::OK),
        ] {
            env.app
                .call("GET", &uri, cookie, Value::Null)
                .await
                .expect(status);
        }
    }
    for (path, status) in [
        ("graph?maxDepth=0", StatusCode::BAD_REQUEST),
        ("graph?maxDepth=26", StatusCode::BAD_REQUEST),
        ("graph?direction=sideways", StatusCode::BAD_REQUEST),
        ("graph?focusNodeId=dataset:nope", StatusCode::NOT_FOUND),
        ("impact", StatusCode::BAD_REQUEST),
        (
            "impact?nodeId=dataset:ds&direction=both",
            StatusCode::BAD_REQUEST,
        ),
        ("impact?nodeId=dataset:ds&column=x", StatusCode::BAD_REQUEST),
        ("impact?nodeId=dataset:nope", StatusCode::NOT_FOUND),
    ] {
        let uri = format!("/api/v1/lineage/{path}");
        let response = env.app.call("GET", &uri, &editor.cookie, Value::Null).await;
        assert_eq!(response.status, status, "{path}: {}", response.text());
    }
}

#[tokio::test]
async fn ac_15_nodes_list_the_schedules_that_run_them() {
    let env = Env::new().await;
    let schedule = env
        .app
        .call(
            "POST",
            "/api/v1/schedules",
            &env.admin.cookie,
            json!({ "name": "nightly", "cron": "0 2 * * *", "timezone": "UTC",
                "syncPipelineIds": [env.pipeline],
                    "dbt": { "projectId": env.project, "command": "build" } }),
        )
        .await
        .expect(StatusCode::CREATED);
    let listed = json!([{ "id": schedule["id"], "name": "nightly", "paused": false }]);
    let nodes = [
        format!("sync_pipeline:{}", env.pipeline),
        env.model("stg_orders"),
        env.model("fct_sales"),
    ];

    let graph = env.get("graph").await;
    for id in &nodes {
        assert_eq!(node(&graph, id)["schedules"], listed, "{id}");
    }
    assert_eq!(
        node(&graph, &env.table("raw_orders"))["schedules"],
        json!([])
    );

    let uri = format!("/api/v1/schedules/{}", id_of(&schedule));
    env.app
        .call("DELETE", &uri, &env.admin.cookie, Value::Null)
        .await
        .expect(StatusCode::NO_CONTENT);
    let graph = env.get("graph").await;
    for id in &nodes {
        assert_eq!(node(&graph, id)["schedules"], json!([]), "{id}");
    }
}

#[tokio::test]
async fn ac_16_deleted_processes_leave_the_map() {
    let env = Env::new().await;
    for path in [
        format!("sync-pipelines/{}", env.pipeline),
        format!("dbt-projects/{}", env.project),
    ] {
        env.app
            .call(
                "DELETE",
                &format!("/api/v1/{path}"),
                &env.admin.cookie,
                Value::Null,
            )
            .await
            .expect(StatusCode::NO_CONTENT);
    }
    let table = env.table("fct_sales");
    for result in [
        env.get("graph").await,
        env.get(&format!("impact?nodeId={table}")).await,
        env.get(&format!("impact?nodeId={table}&direction=upstream"))
            .await,
    ] {
        let text = result.to_string();
        assert!(
            !text.contains(&env.pipeline) && !text.contains(&env.project),
            "{text}"
        );
    }
    // The dataset still reads the table.
    assert!(has_edge(
        &env.get("graph").await,
        &table,
        "dataset:ds",
        "queries"
    ));
}

#[tokio::test]
async fn ec_02_cycles_in_a_manifest_end() {
    let env = Env::new().await;
    import(
        &env.app,
        &env.admin,
        &env.project,
        vec![
            dbt_node("model", "a", &["model.shop.b", "model.shop.a"]),
            dbt_node("model", "b", &["model.shop.a"]),
        ],
    )
    .await;
    let result = env
        .get(&format!("impact?nodeId={}&maxDepth=25", env.model("a")))
        .await;
    assert_eq!(impacted(&result, &env.model("b")).unwrap()["distance"], 1);
    assert!(impacted(&result, &env.model("a")).is_none());
    assert_eq!(result["truncated"], false);
}

/// The status comes from the newest check, and only if it checked this version.
#[tokio::test]
async fn a_contract_status_is_dropped_when_the_dataset_changes() {
    let env = Env::new().await;
    let status = || async { node(&env.get("graph").await, "dataset:ds")["contractStatus"].clone() };
    assert_eq!(status().await, "none");

    let hash: String = sqlx::query_scalar("SELECT blob_hash FROM datasets WHERE id = 'ds'")
        .fetch_one(&env.app.pool)
        .await
        .unwrap();
    env.commit(
        json!(env.commit),
        vec![
            json!({ "assetType": "dataset", "assetId": "ds", "action": "update",
            "baseBlobHash": hash,
            "payload": { "name": "Sales DS", "connectorId": env.warehouse,
                "sql": "SELECT * FROM analytics.fct_sales",
                "contract": { "columns": [
                    { "name": "id", "expectedType": "int64", "nullable": false }
                ] } } }),
        ],
    )
    .await;
    assert_eq!(status().await, "unchecked");

    for (id, passed, at, expected) in [
        ("old", true, "2020-01-01T00:00:00.000Z", "unchecked"),
        ("ok", true, "2999-01-01T00:00:00.000Z", "passed"),
        ("bad", false, "2999-01-02T00:00:00.000Z", "violated"),
    ] {
        sqlx::query(
            "INSERT INTO contract_check_runs
                 (id, target_type, target_id, passed, violations_json, elapsed_ms, checked_by, checked_at)
             VALUES (?, 'dataset', 'ds', ?, '[]', 1, ?, ?)",
        )
        .bind(id)
        .bind(passed)
        .bind(&env.admin.id)
        .bind(at)
        .execute(&env.app.pool)
        .await
        .unwrap();
        assert_eq!(status().await, expected, "{id}");
    }
}

/// A check from before the last build says nothing about the model of today.
#[tokio::test]
async fn a_contract_status_of_a_rebuilt_dbt_model_is_unchecked() {
    let env = Env::new().await;
    let model = env.model("stg_orders");
    sqlx::query("UPDATE dbt_nodes SET contract_enforced = 1 WHERE name = 'stg_orders'")
        .execute(&env.app.pool)
        .await
        .unwrap();
    for (id, at, expected) in [
        ("before", "2020-01-01T00:00:00.000Z", "unchecked"),
        ("after", "2999-01-01T00:00:00.000Z", "passed"),
    ] {
        sqlx::query(
            "INSERT INTO contract_check_runs
                 (id, target_type, target_id, passed, violations_json, elapsed_ms, checked_by, checked_at)
             VALUES (?, 'dbt_model', ?, 1, '[]', 1, ?, ?)",
        )
        .bind(id)
        .bind(format!("{}:model.shop.stg_orders", env.project))
        .bind(&env.admin.id)
        .bind(at)
        .execute(&env.app.pool)
        .await
        .unwrap();
        let graph = env.get("graph").await;
        assert_eq!(node(&graph, &model)["contractStatus"], expected, "{id}");
    }
}

/// NFR-2. A debug build is too slow for the limit, so only a release build checks it:
/// `cargo test --release -p calma-api --test spec02_lineage_tests nfr_02 -- --nocapture`
#[tokio::test]
async fn nfr_02_a_thousand_nodes_answer_in_200_ms() {
    let env = Env::new().await;
    let names: Vec<_> = (0..400).map(|i| format!("m{i:03}")).collect();
    let ids: Vec<_> = names.iter().map(|n| format!("model.shop.{n}")).collect();
    let nodes = (0..400)
        .map(|i| {
            let parents: Vec<_> = ids[..i].iter().rev().take(6).map(String::as_str).collect();
            dbt_node("model", &names[i], &parents)
        })
        .collect();
    import(&env.app, &env.admin, &env.project, nodes).await;
    let mut parent = env.commit.clone();
    // Every dashboard is published at its own commit.
    for i in 0..50 {
        let (ds, ch, dash) = (format!("ds{i}"), format!("ch{i}"), format!("dash{i}"));
        parent = env
            .commit(
                json!(parent),
                vec![
                    mutation(
                        "dataset",
                        &ds,
                        json!({ "name": ds, "connectorId": env.warehouse,
                        "sql": format!("SELECT * FROM analytics.m{i:03}") }),
                    ),
                    mutation(
                        "chart",
                        &ch,
                        json!({ "name": ch, "datasetId": ds,
                        "chartType": "table", "metricIds": [], "dimensionColumns": ["id"] }),
                    ),
                    mutation(
                        "dashboard",
                        &dash,
                        json!({ "title": dash, "filters": [],
                        "layout": [{ "chartId": ch, "x": 0, "y": 0, "w": 6, "h": 4 }] }),
                    ),
                ],
            )
            .await;
        env.app
            .call(
                "POST",
                &format!("/api/v1/dashboards/{dash}/publish"),
                &env.admin.cookie,
                json!({ "commitId": parent }),
            )
            .await
            .expect(StatusCode::OK);
    }
    let graph = env.get("graph").await;
    println!(
        "{} nodes, {} edges",
        graph["nodes"].as_array().unwrap().len(),
        graph["edges"].as_array().unwrap().len()
    );
    let result = env
        .get(&format!("impact?nodeId={}&maxDepth=25", env.model("m000")))
        .await;
    assert_eq!(result["summary"]["criticalPublishedDashboards"], 50);

    for path in [
        "graph".to_string(),
        format!("impact?nodeId={}&maxDepth=25", env.model("m000")),
    ] {
        let mut times = Vec::new();
        for _ in 0..20 {
            let start = std::time::Instant::now();
            env.get(&path).await;
            times.push(start.elapsed().as_millis());
        }
        times.sort_unstable();
        println!("{path}: p50 {} ms, p95 {} ms", times[9], times[18]);
        if !cfg!(debug_assertions) {
            assert!(times[18] < 200, "{path}: {times:?}");
        }
    }
}
