//! Calma Spec 03 M1 — schedules over the API.
//!
//! Drives the real router against a real SQLite store. The scheduler gets a
//! test clock (`NFR-4`).

mod common;

use std::sync::Arc;

use axum::http::StatusCode;
use calma_scheduler::Scheduler;
use calma_store::SqliteStore;
use common::{id_of, Caller, TestApp};
use jiff::{SignedDuration, Timestamp};
use serde_json::{json, Value};

const NULL: Value = Value::Null;

struct Env {
    app: TestApp,
    admin: Caller,
    editor: Caller,
    /// Two pipelines and a `dbt` project.
    p1: String,
    p2: String,
    dbt: String,
}

impl Env {
    async fn new() -> Self {
        let app = TestApp::new().await;
        let admin = app.admin().await;
        let editor = app.user(&admin, "erin", "editor").await;
        let pg = app.connector(&admin, "pg", "postgres").await;
        let ch = app.connector(&admin, "ch", "clickhouse").await;
        let p1 = app.pipeline(&admin, "orders", &pg, &ch).await;
        let p2 = app.pipeline(&admin, "customers", &pg, &ch).await;
        let dbt = app.dbt_project(&admin, "shop", &ch).await;
        Self {
            app,
            admin,
            editor,
            p1,
            p2,
            dbt,
        }
    }

    async fn schedule(&self, by: &Caller, name: &str, syncs: &[&String]) -> Value {
        self.app
            .call(
                "POST",
                "/api/v1/schedules",
                &by.cookie,
                json!({
                    "name": name, "cron": "0 6 * * *", "timezone": "Asia/Jakarta",
                    "syncPipelineIds": syncs, "dbt": null,
                }),
            )
            .await
            .expect(StatusCode::CREATED)
    }

    async fn get(&self, uri: &str) -> Value {
        self.app
            .call("GET", uri, &self.editor.cookie, NULL)
            .await
            .expect(StatusCode::OK)
    }

    async fn run(&self, id: &str, by: &Caller) -> Value {
        self.app
            .call(
                "POST",
                &format!("/api/v1/schedules/{id}/run"),
                &by.cookie,
                NULL,
            )
            .await
            .expect(StatusCode::ACCEPTED)
    }

    async fn tick(&self, now: Timestamp) {
        let store = SqliteStore::connect(&self.app.dir.path().join("calma.db"))
            .await
            .unwrap();
        Scheduler::new(Arc::new(store)).tick(now).await;
    }

    /// Ends all runs without a worker.
    async fn end_runs(&self) {
        sqlx::query("UPDATE sync_runs SET status = 'success'")
            .execute(&self.app.pool)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn ac_01_schedule_validation() {
    let env = Env::new().await;
    let good = json!({
        "name": "nightly", "cron": "0 6 * * *", "timezone": "Asia/Jakarta",
        "syncPipelineIds": [env.p1], "dbt": null,
    });
    let dbt = |fields: Value| {
        let mut target = json!({ "projectId": env.dbt, "command": "build" });
        target
            .as_object_mut()
            .unwrap()
            .extend(fields.as_object().unwrap().clone());
        json!({ "dbt": target })
    };
    let cases = [
        (json!({ "cron": "* * * * * *" }), "cron"),
        (json!({ "cron": "@daily" }), "cron"),
        (json!({ "cron": "61 * * * *" }), "cron"),
        (json!({ "cron": "0 0 30 2 *" }), "cron"),
        (json!({ "cron": null }), "cron"),
        (json!({ "timezone": "Mars/Base" }), "timezone"),
        (json!({ "timezone": "" }), "timezone"),
        (json!({ "syncPipelineIds": [] }), "syncPipelineIds"),
        (
            json!({ "syncPipelineIds": [env.p1, env.p1] }),
            "syncPipelineIds",
        ),
        (
            json!({ "syncPipelineIds": (0..51).map(|i| i.to_string()).collect::<Vec<_>>() }),
            "syncPipelineIds",
        ),
        (json!({ "name": "  " }), "name"),
        (json!({ "description": "x".repeat(2001) }), "description"),
        (json!({ "ownerId": "nobody" }), "owner"),
        (dbt(json!({ "command": "compile" })), "dbt.command"),
        (
            dbt(json!({ "select": "--profiles-dir /tmp" })),
            "dbt.select",
        ),
    ];
    for (wrong, field) in cases {
        let mut body = good.clone();
        body.as_object_mut()
            .unwrap()
            .extend(wrong.as_object().unwrap().clone());
        let error = env
            .app
            .call("POST", "/api/v1/schedules", &env.editor.cookie, body)
            .await
            .expect(StatusCode::BAD_REQUEST);
        assert_eq!(error["error"]["code"], "VALIDATION_ERROR", "{wrong}");
        let message = error["error"]["message"].as_str().unwrap().to_string();
        assert!(message.contains(field), "{wrong}: {message}");
    }
    // FR-4: the store refuses targets that do not exist (any more).
    for gone in [
        json!({ "syncPipelineIds": [env.p1, "nope"] }),
        dbt(json!({ "projectId": "nope" })),
    ] {
        let mut body = good.clone();
        body.as_object_mut()
            .unwrap()
            .extend(gone.as_object().unwrap().clone());
        env.app
            .call("POST", "/api/v1/schedules", &env.editor.cookie, body)
            .await
            .expect(StatusCode::CONFLICT);
    }
    assert_eq!(env.get("/api/v1/schedules").await, json!([]));
    assert_eq!(
        env.app
            .count("SELECT COUNT(*) FROM audit_events WHERE target_type = 'schedule'")
            .await,
        0
    );

    let preview = env
        .app
        .call(
            "POST",
            "/api/v1/schedules/preview",
            &env.editor.cookie,
            json!({ "cron": "0 6 * * *", "timezone": "Asia/Jakarta" }),
        )
        .await
        .expect(StatusCode::OK);
    let times = preview["occurrences"].as_array().unwrap();
    assert_eq!(times.len(), 5);
    for time in times {
        assert!(time.as_str().unwrap().ends_with("T23:00:00.000Z"), "{time}");
    }

    // The name is unique.
    env.schedule(&env.editor, "nightly", &[&env.p1]).await;
    env.app
        .call("POST", "/api/v1/schedules", &env.editor.cookie, good)
        .await
        .expect(StatusCode::CONFLICT);
}

#[tokio::test]
async fn ac_01_viewers_have_no_access() {
    let env = Env::new().await;
    let viewer = env.app.user(&env.admin, "vic", "viewer").await;
    let id = id_of(&env.schedule(&env.editor, "nightly", &[&env.p1]).await);
    for (method, uri) in [
        ("GET", "/api/v1/schedules".to_string()),
        ("POST", "/api/v1/schedules".to_string()),
        ("POST", "/api/v1/schedules/preview".to_string()),
        ("GET", format!("/api/v1/schedules/{id}")),
        ("PATCH", format!("/api/v1/schedules/{id}")),
        ("DELETE", format!("/api/v1/schedules/{id}")),
        ("POST", format!("/api/v1/schedules/{id}/run")),
        ("GET", "/api/v1/activity/fires".to_string()),
    ] {
        let body = if method == "GET" { NULL } else { json!({}) };
        env.app
            .call(method, &uri, &viewer.cookie, body.clone())
            .await
            .expect(StatusCode::FORBIDDEN);
        env.app
            .call(method, &uri, "", body)
            .await
            .expect(StatusCode::UNAUTHORIZED);
    }
}

/// FR-1 and FR-7: a change keeps the other fields, and only a new time or a
/// pause moves the next run.
#[tokio::test]
async fn a_schedule_can_be_changed_paused_and_resumed() {
    let env = Env::new().await;
    let created = env
        .app
        .call(
            "POST",
            "/api/v1/schedules",
            &env.editor.cookie,
            json!({
                "name": "nightly", "cron": " 0  6 * * * ", "timezone": "Asia/Jakarta",
                "syncPipelineIds": [env.p2, env.p1],
                "dbt": { "projectId": env.dbt, "command": "build", "select": "tag:nightly" },
            }),
        )
        .await
        .expect(StatusCode::CREATED);
    let uri = format!("/api/v1/schedules/{}", id_of(&created));
    assert_eq!(created["cron"], "0 6 * * *");
    assert_eq!(created["syncPipelineIds"], json!([env.p2, env.p1]));
    assert_eq!(
        created["dbt"],
        json!({
            "projectId": env.dbt, "command": "build", "select": "tag:nightly", "exclude": null,
        })
    );
    assert_eq!(created["owner"]["id"], env.editor.id.as_str());
    assert_eq!(created["lastFire"], NULL);
    assert_eq!(created["paused"], false);
    let next = created["nextFireAt"].clone();
    assert!(next.as_str().unwrap().ends_with("T23:00:00.000Z"));

    let patch = |body: Value| env.app.call("PATCH", &uri, &env.admin.cookie, body);
    let changed = patch(json!({ "description": "For finance" }))
        .await
        .expect(StatusCode::OK);
    assert_eq!(changed["description"], "For finance");
    assert_eq!(changed["nextFireAt"], next);
    assert_eq!(changed["dbt"], created["dbt"]);
    assert_eq!(changed["owner"], created["owner"]);

    let changed = patch(json!({ "dbt": null, "cron": "30 7 * * *" }))
        .await
        .expect(StatusCode::OK);
    assert_eq!(changed["dbt"], NULL);
    assert!(changed["nextFireAt"]
        .as_str()
        .unwrap()
        .ends_with("T00:30:00.000Z"));

    let paused = patch(json!({ "paused": true }))
        .await
        .expect(StatusCode::OK);
    assert_eq!(
        (&paused["paused"], &paused["nextFireAt"]),
        (&json!(true), &NULL)
    );
    let resumed = patch(json!({ "paused": false }))
        .await
        .expect(StatusCode::OK);
    assert_eq!(resumed["nextFireAt"], changed["nextFireAt"]);

    // The last target cannot be removed.
    let error = patch(json!({ "syncPipelineIds": [] }))
        .await
        .expect(StatusCode::BAD_REQUEST);
    assert_eq!(error["error"]["code"], "VALIDATION_ERROR");

    let events = env
        .app
        .events_named(&id_of(&created), "schedule.update")
        .await;
    assert_eq!(events.len(), 4);
    let changes = events[1].changes();
    assert_eq!(changes["cron"], (json!("0 6 * * *"), json!("30 7 * * *")));
    assert_eq!(changes.len(), 2, "{changes:?}");
    assert_eq!(events[1].actor_id.as_deref(), Some(env.admin.id.as_str()));
}

/// Two editors change different fields at the same time: both changes stay.
#[tokio::test]
async fn changes_at_the_same_time_do_not_undo_each_other() {
    let env = Env::new().await;
    let id = id_of(&env.schedule(&env.editor, "nightly", &[&env.p1]).await);
    let uri = format!("/api/v1/schedules/{id}");
    for round in 0..20 {
        let paused = round % 2 == 0;
        let description = format!("round {round}");
        let (a, b) = tokio::join!(
            env.app.call(
                "PATCH",
                &uri,
                &env.admin.cookie,
                json!({ "paused": paused })
            ),
            env.app.call(
                "PATCH",
                &uri,
                &env.editor.cookie,
                json!({ "description": description })
            ),
        );
        a.expect(StatusCode::OK);
        b.expect(StatusCode::OK);
        let now = env.get(&uri).await;
        assert_eq!(now["paused"], paused, "round {round}");
        assert_eq!(now["description"], description, "round {round}");
        assert_eq!(now["nextFireAt"].is_null(), paused, "round {round}");
    }
}

#[tokio::test]
async fn ac_09_owners_and_deletion() {
    let env = Env::new().await;
    let olga = env.app.user(&env.admin, "olga", "editor").await;
    let first = env.schedule(&olga, "first", &[&env.p1]).await;
    let second = id_of(&env.schedule(&env.editor, "second", &[&env.p2]).await);
    let third = id_of(&env.schedule(&env.editor, "third", &[&env.p2]).await);
    let first_id = id_of(&first);
    // The third schedule gets a finished fire.
    let fire = env.run(&third, &env.editor).await;
    assert_eq!(fire["status"], "open");
    assert_eq!(fire["trigger"], "manual");
    env.app
        .call(
            "POST",
            &format!("/api/v1/schedules/{third}/run"),
            &env.editor.cookie,
            NULL,
        )
        .await
        .expect(StatusCode::CONFLICT);
    env.tick(Timestamp::now()).await;
    env.end_runs().await;
    env.tick(Timestamp::now()).await;

    // The first one is due after its owner was disabled.
    env.app
        .call(
            "PATCH",
            &format!("/api/v1/users/{}", olga.id),
            &env.admin.cookie,
            json!({ "disabled": true }),
        )
        .await
        .expect(StatusCode::OK);
    env.app
        .call(
            "PATCH",
            &format!("/api/v1/schedules/{second}"),
            &env.editor.cookie,
            json!({ "paused": true }),
        )
        .await
        .expect(StatusCode::OK);
    let due: Timestamp = first["nextFireAt"].as_str().unwrap().parse().unwrap();
    env.tick(due).await;
    env.end_runs().await;
    env.tick(due + SignedDuration::from_secs(2)).await;
    env.run(&first_id, &env.editor).await;
    env.tick(due + SignedDuration::from_secs(4)).await;
    env.end_runs().await;
    env.tick(due + SignedDuration::from_secs(6)).await;

    let fires = env
        .get(&format!("/api/v1/activity/fires?scheduleId={first_id}"))
        .await;
    let mut starts: Vec<_> = fires["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            assert_eq!(f["status"], "success");
            assert_eq!(f["runs"][0]["targetName"], "orders");
            (
                f["trigger"].as_str().unwrap(),
                f["startedBy"]["name"].as_str().unwrap(),
                f["startedBy"]["disabled"].as_bool().unwrap(),
            )
        })
        .collect();
    starts.sort();
    assert_eq!(starts, [("cron", "olga", true), ("manual", "erin", false)]);
    let runs = env
        .get(&format!("/api/v1/activity/runs?processId={}", env.p1))
        .await;
    let run_of_cron = runs["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["startedBy"]["name"] == "olga")
        .expect("the cron run belongs to the owner");
    assert_eq!(run_of_cron["schedule"]["id"], first_id.as_str());
    assert_eq!(run_of_cron["schedule"]["name"], "first");
    assert_eq!(run_of_cron["schedule"]["attempt"], 1);

    // Delete the third schedule, then the pipeline that the second one uses.
    let third_uri = format!("/api/v1/schedules/{third}");
    let delete = |uri: String| async {
        let uri = uri;
        env.app.call("DELETE", &uri, &env.editor.cookie, NULL).await
    };
    delete(third_uri.clone())
        .await
        .expect(StatusCode::NO_CONTENT);
    let pipeline = format!("/api/v1/sync-pipelines/{}", env.p2);
    let error = delete(pipeline.clone()).await.expect(StatusCode::CONFLICT);
    assert_eq!(error["error"]["details"]["scheduleIds"], json!([second]));
    delete(format!("/api/v1/schedules/{second}"))
        .await
        .expect(StatusCode::NO_CONTENT);
    delete(pipeline).await.expect(StatusCode::NO_CONTENT);

    for (method, uri) in [
        ("GET", third_uri.clone()),
        ("PATCH", third_uri.clone()),
        ("DELETE", third_uri.clone()),
        ("POST", format!("{third_uri}/run")),
    ] {
        env.app
            .call(method, &uri, &env.editor.cookie, json!({}))
            .await
            .expect(StatusCode::NOT_FOUND);
    }
    env.schedule(&env.editor, "third", &[&env.p1]).await;

    let fires = env
        .get(&format!("/api/v1/activity/fires?scheduleId={third}"))
        .await;
    assert_eq!(
        fires["items"][0]["schedule"],
        json!({ "id": third, "name": "third", "deleted": true })
    );
    let changes = env
        .get(&format!(
            "/api/v1/activity/changes?targetType=schedule&targetId={third}"
        ))
        .await;
    let actions: Vec<_> = changes["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| c["action"].as_str().unwrap())
        .collect();
    assert_eq!(actions, ["schedule.delete", "schedule.create"]);
    assert_eq!(
        changes["items"][0]["target"],
        json!({ "type": "schedule", "id": third, "name": "third", "deleted": true })
    );
}

/// FR-19: paging and filters.
#[tokio::test]
async fn fires_have_pages_and_filters() {
    let env = Env::new().await;
    let id = id_of(&env.schedule(&env.editor, "nightly", &[&env.p1]).await);
    for i in 0..5 {
        env.run(&id, &env.editor).await;
        sqlx::query("UPDATE schedule_fires SET status = ?, created_at = ? WHERE status = 'open'")
            .bind(if i == 0 { "failed" } else { "success" })
            .bind(format!("2027-01-0{}T00:00:00.000Z", i / 2 + 1))
            .execute(&env.app.pool)
            .await
            .unwrap();
        // Two manual fires of one schedule need different milliseconds.
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }

    let mut seen = Vec::new();
    let mut cursor = String::new();
    loop {
        let page = env
            .get(&format!(
                "/api/v1/activity/fires?limit=2&cursor={}",
                cursor.replace('|', "%7C")
            ))
            .await;
        seen.extend(page["items"].as_array().unwrap().iter().map(id_of));
        match page["nextCursor"].as_str() {
            Some(next) => cursor = next.to_string(),
            None => break,
        }
    }
    assert_eq!(seen.len(), 5);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 5, "no fire twice");

    for (filter, expected) in [
        ("status=failed", 1),
        ("status=open", 0),
        ("from=2027-01-02T00:00:00Z", 3),
        ("to=2027-01-02T00:00:00Z", 2),
        ("scheduleId=other", 0),
    ] {
        let page = env.get(&format!("/api/v1/activity/fires?{filter}")).await;
        assert_eq!(
            page["items"].as_array().unwrap().len(),
            expected,
            "{filter}"
        );
    }
    for wrong in ["status=queued", "from=yesterday", "cursor=x"] {
        env.app
            .call(
                "GET",
                &format!("/api/v1/activity/fires?{wrong}"),
                &env.editor.cookie,
                NULL,
            )
            .await
            .expect(StatusCode::BAD_REQUEST);
    }
}
