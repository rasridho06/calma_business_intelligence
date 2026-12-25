//! Calma Spec 03 M2 — alert destinations over the API, and what an alert must
//! not contain.
//!
//! The router, the store, the sync worker, the scheduler, and the delivery are
//! the real ones. Only PostgreSQL and the receiver are small local listeners.

mod common;

use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use calma_core::{HostAllowlist, SecretCipher};
use calma_scheduler::{AlertSender, AlertWorker, Scheduler};
use calma_store::SqliteStore;
use calma_sync::{SyncWorker, WorkerConfig};
use common::{id_of, pipeline_body, TestApp};
use jiff::Timestamp;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const NULL: Value = Value::Null;
const DESTINATIONS: &str = "/api/v1/alert-destinations";
/// 32 bytes.
const SECRET: &str = "c2lnbmluZy1zZWNyZXQtc2lnbmluZy1zZWNyZXQtMTI=";
const DB_PASSWORD: &str = "hunter2-db-password";

/// Accepts every message and keeps the raw requests.
async fn receiver() -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let received = Arc::new(Mutex::new(Vec::new()));
    let all = received.clone();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut data = Vec::new();
            let mut part = [0; 4096];
            while !data.ends_with(b"}") {
                let n = socket.read(&mut part).await.unwrap_or(0);
                if n == 0 {
                    break;
                }
                data.extend_from_slice(&part[..n]);
            }
            all.lock()
                .unwrap()
                .push(String::from_utf8_lossy(&data).to_string());
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 2\r\nconnection: close\r\n\r\nok")
                .await;
        }
    });
    (address, received)
}

/// A PostgreSQL server whose error repeats the password.
async fn postgres_that_repeats_the_password() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            loop {
                let length = socket.read_u32().await.unwrap_or(0) as usize;
                if length < 8 {
                    break;
                }
                let mut message = vec![0; length - 4];
                socket.read_exact(&mut message).await.unwrap();
                if message == 80_877_103_u32.to_be_bytes() {
                    socket.write_all(b"N").await.unwrap(); // no TLS
                    continue;
                }
                let fields = format!("SFATAL\0VFATAL\0C28P01\0Mwrong password {DB_PASSWORD}\0\0");
                socket.write_u8(b'E').await.unwrap();
                socket.write_u32(fields.len() as u32 + 4).await.unwrap();
                socket.write_all(fields.as_bytes()).await.unwrap();
                break;
            }
        }
    });
    port
}

struct Localhost;

impl Resolve for Localhost {
    fn resolve(&self, _: Name) -> Resolving {
        let address = SocketAddr::from(([127, 0, 0, 1], 0));
        Box::pin(async move { Ok(Box::new(std::iter::once(address)) as Addrs) })
    }
}

#[derive(Clone, Default)]
struct Logs(Arc<Mutex<Vec<u8>>>);

impl Write for Logs {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(data);
        Ok(data.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[tokio::test]
async fn ac_13_no_secret_leaves_calma() {
    let logs = Logs::default();
    let writer = logs.clone();
    tracing_subscriber::fmt()
        .with_max_level(tracing_subscriber::filter::LevelFilter::TRACE)
        .with_writer(move || writer.clone())
        .init();

    let (address, received) = receiver().await;
    let app =
        TestApp::with_env(&[("CALMA_ALERT_HOST_ALLOWLIST", "127.0.0.1,hooks.slack.com")]).await;
    let admin = app.admin().await;
    let mut answers = Vec::new();

    let hook = app
        .call(
            "POST",
            DESTINATIONS,
            &admin.cookie,
            json!({
                "name": "ops", "type": "webhook", "signingSecret": SECRET,
                "url": format!("http://{address}/hook/webhook-path-token"),
            }),
        )
        .await;
    answers.push(hook.text());
    let hook = id_of(&hook.expect(StatusCode::CREATED));
    let slack = app
        .call(
            "POST",
            DESTINATIONS,
            &admin.cookie,
            json!({
                "name": "team", "type": "slack",
                "url": format!("http://hooks.slack.com:{}/services/slack-token", address.port()),
            }),
        )
        .await;
    answers.push(slack.text());
    let slack = slack.expect(StatusCode::CREATED);
    assert_eq!(slack["urlHost"], "hooks.slack.com");

    let source = app
        .call(
            "POST",
            "/api/v1/connectors",
            &admin.cookie,
            json!({
                "name": "pg", "type": "postgres", "host": "127.0.0.1",
                "port": postgres_that_repeats_the_password().await, "database": "appdb",
                "username": "calma", "password": DB_PASSWORD,
            }),
        )
        .await
        .expect(StatusCode::CREATED);
    let target = app.connector(&admin, "ch", "clickhouse").await;
    let pipeline = app
        .pipeline(&admin, "orders", &id_of(&source), &target)
        .await;
    let schedule = app
        .call(
            "POST",
            "/api/v1/schedules",
            &admin.cookie,
            json!({
                "name": "<!channel> nightly", "cron": "0 6 * * *", "timezone": "UTC",
                "syncPipelineIds": [pipeline],
            }),
        )
        .await
        .expect(StatusCode::CREATED);
    assert_eq!(schedule["alertsEnabled"], true);
    app.call(
        "POST",
        &format!("/api/v1/schedules/{}/run", id_of(&schedule)),
        &admin.cookie,
        NULL,
    )
    .await
    .expect(StatusCode::ACCEPTED);

    // The loops of the server, with the key of `TestApp`.
    let store = Arc::new(
        SqliteStore::connect(&app.dir.path().join("calma.db"))
            .await
            .unwrap(),
    );
    let cipher = Arc::new(SecretCipher::from_key_bytes([0x11; 32]));
    let allowlist = HostAllowlist::parse("127.0.0.1,hooks.slack.com").unwrap();
    let sender = AlertSender::new(cipher.clone(), Some(allowlist)).with_dns(Arc::new(Localhost));
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = SyncWorker::new(store.clone(), cipher, None, WorkerConfig::default());
    let worker = tokio::spawn(async move { worker.run(stopped).await });
    let scheduler = Scheduler::new(store.clone());
    let alerts = AlertWorker::new(store.clone(), sender);
    tokio::time::timeout(Duration::from_secs(20), async {
        while received.lock().unwrap().len() < 2 {
            scheduler.tick(Timestamp::now()).await;
            alerts.tick(Timestamp::now()).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("both destinations must get the alert");
    alerts.tick(Timestamp::now()).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let tested = app
        .call(
            "POST",
            &format!("{DESTINATIONS}/{hook}/test"),
            &admin.cookie,
            NULL,
        )
        .await;
    assert_eq!(
        tested.expect(StatusCode::OK),
        json!({ "delivered": true, "error": null })
    );

    let received = received.lock().unwrap().clone();
    let (slack_message, webhooks): (Vec<_>, Vec<_>) = received
        .iter()
        .partition(|request| request.contains("/services/slack-token"));
    assert_eq!((slack_message.len(), webhooks.len()), (1, 2));
    assert!(slack_message[0].contains("&lt;!channel&gt; nightly"));
    assert!(slack_message[0].contains("sync orders: "));
    assert!(!slack_message[0].contains("webhook-signature"));
    assert!(webhooks[0].contains("\"type\":\"schedule.failed\""));
    assert!(webhooks[1].contains("\"type\":\"test\""));
    for request in &received {
        assert!(!request.contains(DB_PASSWORD), "{request}");
        assert!(!request.contains(SECRET), "{request}");
    }

    for uri in [
        DESTINATIONS,
        "/api/v1/alert-deliveries",
        "/api/v1/schedules",
        "/api/v1/activity/runs",
        "/api/v1/activity/fires",
        "/api/v1/activity/changes",
    ] {
        let answer = app.call("GET", uri, &admin.cookie, NULL).await;
        assert_eq!(answer.status, StatusCode::OK);
        answers.push(answer.text());
    }
    let deliveries: Value = serde_json::from_str(&answers[3]).unwrap();
    assert_eq!(deliveries.as_array().unwrap().len(), 2);
    for delivery in deliveries.as_array().unwrap() {
        assert_eq!(delivery["status"], "sent", "{delivery}");
        assert_eq!(delivery["scheduleName"], "<!channel> nightly");
    }

    let mut database = Vec::new();
    for file in std::fs::read_dir(app.dir.path()).unwrap() {
        let path = file.unwrap().path();
        if path.is_file() {
            database.extend(std::fs::read(path).unwrap());
        }
    }
    let logs = String::from_utf8_lossy(&logs.0.lock().unwrap()).to_string();
    assert!(logs.contains("starting new connection"), "HTTP is logged");
    let database = String::from_utf8_lossy(&database).to_string();
    assert!(database.contains("schedule.failed"));
    for secret in ["webhook-path-token", "slack-token", SECRET, DB_PASSWORD] {
        assert!(!database.contains(secret), "{secret} is in the database");
        assert!(!answers.concat().contains(secret), "{secret} is in the API");
        let line = logs.lines().find(|line| line.contains(secret));
        assert_eq!(line, None, "{secret} is in the logs");
    }
}

#[tokio::test]
async fn destinations_are_checked_and_only_for_admins() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let editor = app.user(&admin, "erin", "editor").await;
    let good = json!({
        "name": "ops", "type": "webhook", "url": "https://hooks.example.com/x",
        "signingSecret": SECRET,
    });
    let with = |field: &str, value: Value| {
        let mut body = good.clone();
        body[field] = value;
        body
    };
    for (body, message) in [
        (with("name", json!(" ")), "name"),
        (with("type", json!("email")), "type"),
        (with("url", NULL), "url"),
        (with("url", json!("example.com/x")), "url"),
        (with("signingSecret", NULL), "signingSecret"),
        (with("signingSecret", json!("c2hvcnQ=")), "signingSecret"),
        (with("type", json!("slack")), "hooks.slack.com"),
        (
            json!({ "name": "s", "type": "slack", "url": "https://hooks.slack.com/x",
                    "signingSecret": SECRET }),
            "signingSecret",
        ),
        (
            json!({ "name": "s", "type": "slack", "url": "https://hooks.slack.com.example.com/x" }),
            "hooks.slack.com",
        ),
        // AC-12: these need no name lookup.
        (with("url", json!("http://example.com")), "not allowed"),
        (with("url", json!("https://127.0.0.1")), "not allowed"),
        (with("url", json!("https://169.254.169.254")), "not allowed"),
        (with("url", json!("https://100.100.100.200")), "not allowed"),
        (
            with("url", json!("https://[::ffff:10.0.0.1]")),
            "not allowed",
        ),
    ] {
        let answer = app
            .call("POST", DESTINATIONS, &admin.cookie, body.clone())
            .await;
        let text = answer.text();
        let answer = answer.expect(StatusCode::BAD_REQUEST);
        assert_eq!(answer["error"]["code"], "VALIDATION_ERROR", "{text}");
        assert!(text.contains(message), "{body}: {text}");
    }

    let created = app
        .call("POST", DESTINATIONS, &admin.cookie, good.clone())
        .await
        .expect(StatusCode::CREATED);
    let id = id_of(&created);
    assert_eq!(
        created,
        json!({
            "id": id, "name": "ops", "type": "webhook", "urlHost": "hooks.example.com",
            "enabled": true,
        })
    );
    app.call("POST", DESTINATIONS, &admin.cookie, good.clone())
        .await
        .expect(StatusCode::CONFLICT);

    let one = format!("{DESTINATIONS}/{id}");
    let test = format!("{one}/test");
    for caller in [&editor, &app.user(&admin, "vic", "viewer").await] {
        for (method, uri) in [
            ("GET", DESTINATIONS),
            ("POST", DESTINATIONS),
            ("PATCH", &one),
            ("DELETE", &one),
            ("POST", &test),
            ("GET", "/api/v1/alert-deliveries"),
        ] {
            let answer = app.call(method, uri, &caller.cookie, NULL).await;
            assert_eq!(answer.status, StatusCode::FORBIDDEN, "{method} {uri}");
        }
    }

    // The URL and the secret stay when they are not sent.
    let stored = || async {
        sqlx::query_as::<_, (Vec<u8>, Option<Vec<u8>>)>(
            "SELECT url_ciphertext, secret_ciphertext FROM alert_destinations",
        )
        .fetch_one(&app.pool)
        .await
        .unwrap()
    };
    let before = stored().await;
    let changed = app
        .call(
            "PATCH",
            &one,
            &admin.cookie,
            json!({ "name": "operations", "enabled": false }),
        )
        .await
        .expect(StatusCode::OK);
    assert_eq!(
        (&changed["name"], &changed["enabled"]),
        (&json!("operations"), &json!(false))
    );
    assert_eq!(stored().await, before);
    app.call("PATCH", &one, &admin.cookie, json!({ "type": "slack" }))
        .await
        .expect(StatusCode::BAD_REQUEST);
    for limit in ["0", "201"] {
        let uri = format!("/api/v1/alert-deliveries?limit={limit}");
        app.call("GET", &uri, &admin.cookie, NULL)
            .await
            .expect(StatusCode::BAD_REQUEST);
    }
    app.call("DELETE", &one, &admin.cookie, NULL)
        .await
        .expect(StatusCode::NO_CONTENT);
    for (method, uri) in [("PATCH", &one), ("DELETE", &one), ("POST", &test)] {
        app.call(method, uri, &admin.cookie, json!({}))
            .await
            .expect(StatusCode::NOT_FOUND);
    }

    let events: Vec<(String, String)> = sqlx::query_as(
        "SELECT action, details_json FROM audit_events
         WHERE target_type = 'alert_destination' ORDER BY created_at, rowid",
    )
    .fetch_all(&app.pool)
    .await
    .unwrap();
    let actions: Vec<&str> = events.iter().map(|(action, _)| action.as_str()).collect();
    assert_eq!(
        actions,
        [
            "alert_destination.create",
            "alert_destination.update",
            "alert_destination.delete"
        ]
    );
    let details: Value = serde_json::from_str(&events[1].1).unwrap();
    assert_eq!(
        details,
        json!({ "name": "operations", "host": "hooks.example.com" })
    );
    let changes = app
        .call("GET", "/api/v1/activity/changes", &editor.cookie, NULL)
        .await;
    assert!(!changes.text().contains("operations"));
}

#[tokio::test]
async fn a_schedule_keeps_its_alert_settings() {
    let app = TestApp::new().await;
    let admin = app.admin().await;
    let pg = app.connector(&admin, "pg", "postgres").await;
    let ch = app.connector(&admin, "ch", "clickhouse").await;
    let pipeline = app
        .call(
            "POST",
            "/api/v1/sync-pipelines",
            &admin.cookie,
            pipeline_body("orders", &pg, &ch),
        )
        .await
        .expect(StatusCode::CREATED);
    let body = |late: Value| {
        json!({
            "name": "nightly", "cron": "0 6 * * *", "timezone": "UTC",
            "syncPipelineIds": [id_of(&pipeline)], "lateAfterMinutes": late,
        })
    };
    let schedules = "/api/v1/schedules";
    for late in [0, 1441] {
        let answer = app
            .call("POST", schedules, &admin.cookie, body(json!(late)))
            .await;
        assert!(answer.text().contains("lateAfterMinutes"));
        answer.expect(StatusCode::BAD_REQUEST);
    }
    let created = app
        .call("POST", schedules, &admin.cookie, body(json!(30)))
        .await
        .expect(StatusCode::CREATED);
    let one = format!("{schedules}/{}", id_of(&created));
    let settings = |dto: &Value| {
        (
            dto["alertsEnabled"].clone(),
            dto["lateAfterMinutes"].clone(),
        )
    };
    assert_eq!(settings(&created), (json!(true), json!(30)));
    for (patch, expected) in [
        (json!({ "alertsEnabled": false }), (json!(false), json!(30))),
        (json!({ "description": "x" }), (json!(false), json!(30))),
        (json!({ "lateAfterMinutes": null }), (json!(false), NULL)),
    ] {
        let dto = app
            .call("PATCH", &one, &admin.cookie, patch)
            .await
            .expect(StatusCode::OK);
        assert_eq!(settings(&dto), expected);
    }
    let changes = app
        .call("GET", "/api/v1/activity/changes", &admin.cookie, NULL)
        .await;
    assert!(changes.text().contains("lateAfterMinutes"));
}
