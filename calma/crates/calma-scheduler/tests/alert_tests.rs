//! Calma Spec 03 M2 — when alerts are created and how they are delivered, on
//! real SQLite files, a real local receiver, and with a test clock (`NFR-4`).

mod common;

use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use calma_core::{ErrorCode, HostAllowlist, SecretCipher};
use calma_scheduler::{format_time, AlertSender, AlertWorker};
use calma_store::{AlertDelivery, AlertDestination, AlertRepo, ScheduleRepo, SyncErrorClass};
use common::{after, t0, Env, HOUR, ROW_DATA, T0};
use hmac::{Hmac, Mac};
use jiff::Timestamp;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use sha2::Sha256;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

const KEY: [u8; 32] = [9; 32];
const FAILED: Option<SyncErrorClass> = Some(SyncErrorClass::Upstream);

fn sender(allowlist: Option<&str>) -> AlertSender {
    AlertSender::new(
        Arc::new(SecretCipher::from_key_bytes([7; 32])),
        allowlist.map(|raw| HostAllowlist::parse(raw).unwrap()),
    )
}

/// Reads one request, headers in lower case.
#[derive(Clone, Debug)]
struct Received {
    head: String,
    body: String,
}

impl Received {
    fn header(&self, name: &str) -> &str {
        self.head
            .lines()
            .find_map(|line| line.strip_prefix(&format!("{name}: ")))
            .unwrap_or_else(|| panic!("no {name} in {}", self.head))
    }
}

struct Receiver {
    address: SocketAddr,
    received: Arc<Mutex<Vec<Received>>>,
    connections: Arc<Mutex<usize>>,
}

impl Receiver {
    /// Gives the answers in order and repeats the last one.
    async fn new(ip: &str, answers: Vec<String>) -> Self {
        let listener = TcpListener::bind((ip, 0)).await.unwrap();
        let receiver = Self {
            address: listener.local_addr().unwrap(),
            received: Arc::default(),
            connections: Arc::default(),
        };
        let (received, connections) = (receiver.received.clone(), receiver.connections.clone());
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                *connections.lock().unwrap() += 1;
                let mut data = Vec::new();
                let request = loop {
                    let mut part = [0; 4096];
                    let n = socket.read(&mut part).await.unwrap_or(0);
                    data.extend_from_slice(&part[..n]);
                    let text = String::from_utf8_lossy(&data).to_string();
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let head = head.replace("\r\n", "\n");
                        let length = head
                            .lines()
                            .find_map(|l| l.strip_prefix("content-length: "));
                        if length.is_none_or(|l| l.parse::<usize>().unwrap() <= body.len()) {
                            break Some(Received {
                                head,
                                body: body.to_string(),
                            });
                        }
                    }
                    if n == 0 || !data.starts_with(b"POST") {
                        break None; // for example TLS
                    }
                };
                let Some(request) = request else { continue };
                let index = {
                    let mut all = received.lock().unwrap();
                    all.push(request);
                    all.len() - 1
                };
                let answer = answers.get(index).or(answers.last()).unwrap();
                let _ = socket
                    .write_all(
                        format!(
                            "HTTP/1.1 {answer}\r\ncontent-length: 4\r\nconnection: close\r\n\r\nbody"
                        )
                        .as_bytes(),
                    )
                    .await;
            }
        });
        receiver
    }

    async fn ok() -> Self {
        Self::new("127.0.0.1", vec!["200 OK".into()]).await
    }

    fn url(&self) -> String {
        format!("http://{}/hook/secret-path", self.address)
    }

    fn all(&self) -> Vec<Received> {
        self.received.lock().unwrap().clone()
    }

    fn connections(&self) -> usize {
        *self.connections.lock().unwrap()
    }
}

/// Answers every name with the next list of addresses; the last one stays.
struct FakeDns(Mutex<Vec<Vec<IpAddr>>>);

impl FakeDns {
    fn new(answers: &[&[&str]]) -> Arc<Self> {
        let parse = |ips: &&[&str]| ips.iter().map(|ip| ip.parse().unwrap()).collect();
        Arc::new(Self(Mutex::new(answers.iter().map(parse).collect())))
    }
}

impl Resolve for FakeDns {
    fn resolve(&self, _: Name) -> Resolving {
        let mut answers = self.0.lock().unwrap();
        let ips = if answers.len() > 1 {
            answers.remove(0)
        } else {
            answers[0].clone()
        };
        let addresses = ips.into_iter().map(|ip| SocketAddr::new(ip, 0));
        Box::pin(async move { Ok(Box::new(addresses) as Addrs) })
    }
}

impl Env {
    async fn destination(&self, sender: &AlertSender, id: &str, kind: &str, url: &str) {
        let mut destination = AlertDestination {
            id: id.into(),
            name: id.into(),
            kind: kind.into(),
            url_ciphertext: Vec::new(),
            url_nonce: Vec::new(),
            secret_ciphertext: None,
            secret_nonce: None,
            url_host: String::new(),
            enabled: true,
            created_at: T0.into(),
            updated_at: T0.into(),
        };
        sender.set_url(&mut destination, url).unwrap();
        if kind == "webhook" {
            sender
                .set_secret(&mut destination, &BASE64.encode(KEY))
                .unwrap();
        }
        self.store
            .create_alert_destination(&destination, "ann")
            .await
            .unwrap();
    }

    async fn send(&self, sender: &AlertSender, now: Timestamp) {
        AlertWorker::new(self.store.clone(), sender.clone())
            .tick(now)
            .await;
    }

    /// Oldest first.
    async fn deliveries(&self) -> Vec<AlertDelivery> {
        let mut all = self.store.list_alert_deliveries(200).await.unwrap();
        all.reverse();
        all
    }

    async fn events(&self) -> Vec<String> {
        self.deliveries()
            .await
            .into_iter()
            .map(|d| d.event)
            .collect()
    }

    async fn next_attempt(&self) -> Timestamp {
        let at: String = sqlx::query_scalar("SELECT next_attempt_at FROM alert_deliveries")
            .fetch_one(self.store.pool())
            .await
            .unwrap();
        at.parse().unwrap()
    }

    /// Fires `s` at `now` and ends it after 10 seconds.
    async fn fire(&self, now: Timestamp, error: Option<SyncErrorClass>) {
        self.tick(now).await;
        let end = now + jiff::SignedDuration::from_secs(10);
        assert!(
            self.end_sync(end, error).await,
            "no sync is queued at {now}"
        );
        self.tick(end).await;
    }

    /// One failed schedule and one destination with a pending alert.
    async fn one_alert(&self, sender: &AlertSender, url: &str) {
        self.schedule("s", "0 0 * * *", &["p1"], false).await;
        self.destination(sender, "hook", "webhook", url).await;
        self.fire(t0(), FAILED).await;
        assert_eq!(self.events().await, ["failed"]);
    }
}

#[tokio::test]
async fn ac_10_alerts_only_on_changes() {
    let env = Env::new().await;
    let sender = sender(None);
    env.destination(&sender, "hook", "webhook", "https://example.com/x")
        .await;
    env.schedule("s", "0 * * * *", &["p1"], false).await;

    for (hour, error) in [(0, None), (1, FAILED), (2, FAILED)] {
        env.fire(after(hour * HOUR), error).await;
    }
    // 03:00 still runs at 04:00, which is skipped, and then fails.
    env.tick(after(3 * HOUR)).await;
    env.tick(after(4 * HOUR)).await;
    assert!(env.end_sync(after(4 * HOUR + 5), FAILED).await);
    env.tick(after(4 * HOUR + 6)).await;
    env.fire(after(5 * HOUR), None).await;
    assert_eq!(
        env.statuses("s").await,
        [
            "success",
            "failed",
            "failed",
            "failed",
            "skipped_overlap",
            "success"
        ]
    );
    assert_eq!(env.events().await, ["failed", "recovered"]);

    // Success after success is silent. Then 25 hours of failures.
    env.fire(after(6 * HOUR), None).await;
    for hour in 7..=32 {
        env.fire(after(hour * HOUR), FAILED).await;
    }
    assert_eq!(
        env.events().await,
        ["failed", "recovered", "failed", "still_failing"]
    );
    let all = env.deliveries().await;
    let day = |i: usize| all[i].created_at.parse::<Timestamp>().unwrap().as_second();
    assert_eq!(day(3) - day(2), 23 * HOUR);
}

#[tokio::test]
async fn ac_10_a_daily_schedule_is_reported_every_day() {
    let env = Env::new().await;
    let sender = sender(None);
    env.destination(&sender, "hook", "webhook", "https://example.com/x")
        .await;
    env.schedule("s", "0 0 * * *", &["p1"], false).await;
    // Every run fails faster than the one before.
    for (day, secs) in [(0, 4000), (1, 300), (2, 20), (3, 10)] {
        let start = day * 24 * HOUR;
        env.tick(after(start)).await;
        assert!(env.end_sync(after(start + secs), FAILED).await);
        env.tick(after(start + secs)).await;
    }
    assert_eq!(
        env.events().await,
        ["failed", "still_failing", "still_failing", "still_failing"]
    );
}

#[tokio::test]
async fn ac_10_a_newer_event_replaces_a_waiting_alert() {
    let env = Env::new().await;
    let sender = sender(Some("127.0.0.1"));
    let receiver = Receiver::new(
        "127.0.0.1",
        vec!["503 Service Unavailable".into(), "200 OK".into()],
    )
    .await;
    env.destination(&sender, "hook", "webhook", &receiver.url())
        .await;
    let mut schedule = env.schedule("s", "0 * * * *", &["p1"], false).await;
    schedule.late_after_minutes = Some(1);
    env.store.update_schedule(&schedule, "ann").await.unwrap();

    env.fire(t0(), FAILED).await;
    env.send(&sender, after(20)).await; // 503
                                        // "late" says nothing about the failure before it, so both stay.
    env.tick(after(HOUR)).await;
    env.tick(after(HOUR + 90)).await;
    let waiting = |all: Vec<AlertDelivery>| {
        all.into_iter()
            .filter(|d| d.status == "pending")
            .map(|d| d.event)
            .collect::<Vec<_>>()
    };
    assert_eq!(waiting(env.deliveries().await), ["failed", "late"]);

    assert!(env.end_sync(after(HOUR + 100), None).await);
    env.tick(after(HOUR + 100)).await;
    let all = env.deliveries().await;
    assert_eq!(
        all[0].last_error.as_deref(),
        Some("replaced by a newer alert")
    );
    assert_eq!(waiting(all), ["recovered"]);
    env.send(&sender, after(HOUR + 101)).await;
    env.send(&sender, after(48 * HOUR)).await;
    let types: Vec<_> = receiver
        .all()
        .iter()
        .map(|r| serde_json::from_str::<serde_json::Value>(&r.body).unwrap()["type"].clone())
        .collect();
    assert_eq!(types, ["schedule.failed", "schedule.recovered"]);
}

#[tokio::test]
async fn ac_13_alerts_carry_no_error_text() {
    let env = Env::new().await;
    let sender = sender(None);
    env.destination(&sender, "hook", "webhook", "https://example.com/x")
        .await;
    env.destination(&sender, "chat", "slack", "https://hooks.slack.com/x")
        .await;
    env.schedule("s", "0 0 * * *", &["p1"], false).await;
    env.schedule("d", "0 0 * * *", &[], true).await;
    env.tick(t0()).await;
    assert!(env.end_sync(after(1), FAILED).await);
    assert!(
        env.end_dbt(
            after(1),
            Some(&format!("DBT_RUNTIME_UNAVAILABLE: {ROW_DATA}"))
        )
        .await
    );
    env.tick(after(2)).await;

    let payloads: Vec<String> = sqlx::query_scalar("SELECT payload_json FROM alert_deliveries")
        .fetch_all(env.store.pool())
        .await
        .unwrap();
    assert_eq!(payloads.len(), 4);
    for payload in &payloads {
        assert!(!payload.contains("jane"), "{payload}");
        assert!(!payload.contains("toInt64"), "{payload}");
    }
    let run = &env.fires("s").await[0].runs[0].id;
    for text in ["the database reported an error", "dbt is not available"] {
        assert_eq!(payloads.iter().filter(|p| p.contains(text)).count(), 2);
    }
    assert_eq!(payloads.iter().filter(|p| p.contains(run)).count(), 2);
}

#[tokio::test]
async fn ac_10_a_late_fire_creates_one_alert() {
    let env = Env::new().await;
    let sender = sender(None);
    env.destination(&sender, "hook", "webhook", "https://example.com/x")
        .await;
    let mut schedule = env.schedule("s", "0 0 * * *", &["p1"], false).await;
    schedule.late_after_minutes = Some(30);
    env.store.update_schedule(&schedule, "ann").await.unwrap();

    env.tick(t0()).await;
    env.tick(after(30 * 60)).await;
    assert!(env.events().await.is_empty());
    for minute in 31..90 {
        env.tick(after(minute * 60)).await;
    }
    assert_eq!(env.events().await, ["late"]);
    // The late fire then fails: a second event of the same fire.
    assert!(env.end_sync(after(90 * 60), FAILED).await);
    env.tick(after(90 * 60 + 1)).await;
    assert_eq!(env.events().await, ["late", "failed"]);
}

#[tokio::test]
async fn who_gets_no_alert_and_who_gets_a_later_one() {
    let env = Env::new().await;
    let sender = sender(None);
    for id in ["on", "off"] {
        env.destination(&sender, id, "webhook", "https://example.com/x")
            .await;
    }
    let mut off = env
        .store
        .get_alert_destination("off")
        .await
        .unwrap()
        .unwrap();
    off.enabled = false;
    assert!(env
        .store
        .update_alert_destination(&off, "ann")
        .await
        .unwrap());

    let mut schedule = env.schedule("s", "0 * * * *", &["p1"], false).await;
    schedule.alerts_enabled = false;
    env.store.update_schedule(&schedule, "ann").await.unwrap();
    env.fire(t0(), FAILED).await;
    assert!(env.events().await.is_empty(), "alerts are off");

    // Turned on while it fails: the next failure is the first message.
    schedule.alerts_enabled = true;
    env.store.update_schedule(&schedule, "ann").await.unwrap();
    env.fire(after(HOUR), FAILED).await;
    env.fire(after(2 * HOUR), FAILED).await;
    let all = env.deliveries().await;
    assert_eq!(all.len(), 1);
    assert_eq!(
        (all[0].event.as_str(), all[0].destination_id.as_str()),
        ("still_failing", "on")
    );

    // A cancelled dbt run ends the fire without an alert.
    env.schedule("only-dbt", "0 0 * * *", &[], true).await;
    env.tick(after(3 * HOUR - 60)).await;
    let run = env.fires("only-dbt").await[0].runs[0].id.clone();
    sqlx::query("UPDATE dbt_runs SET status = 'cancelled', finished_at = ? WHERE id = ?")
        .bind(format_time(after(3 * HOUR - 50)))
        .bind(run)
        .execute(env.store.pool())
        .await
        .unwrap();
    env.tick(after(3 * HOUR - 40)).await;
    assert_eq!(env.statuses("only-dbt").await, ["cancelled"]);
    assert_eq!(env.deliveries().await.len(), 1);

    // An alert that waits while its destination is turned off ends.
    let mut on = env
        .store
        .get_alert_destination("on")
        .await
        .unwrap()
        .unwrap();
    on.enabled = false;
    env.store
        .update_alert_destination(&on, "ann")
        .await
        .unwrap();
    env.send(&sender, after(3 * HOUR)).await;
    let ended = &env.deliveries().await[0];
    assert_eq!((ended.status.as_str(), ended.attempts), ("failed", 0));
    assert_eq!(
        ended.last_error.as_deref(),
        Some("the destination is disabled")
    );
}

#[tokio::test]
async fn ac_11_signed_attempts_until_the_receiver_accepts() {
    let elsewhere = Receiver::ok().await;
    let receiver = Receiver::new(
        "127.0.0.1",
        vec![
            "500 Internal Server Error".into(),
            format!("302 Found\r\nlocation: {}", elsewhere.url()),
            "429 Too Many Requests\r\nretry-after: 120".into(),
            "204 No Content".into(),
        ],
    )
    .await;
    let env = Env::new().await;
    let sender = sender(Some("127.0.0.1"));
    env.one_alert(&sender, &receiver.url()).await;

    let mut waits = Vec::new();
    let mut errors = Vec::new();
    let mut now = after(20);
    for _ in 0..3 {
        env.send(&sender, now).await;
        let next = env.next_attempt().await;
        env.send(&sender, next - jiff::SignedDuration::from_secs(1))
            .await; // too early
        waits.push(next.as_second() - now.as_second());
        errors.push(env.deliveries().await[0].last_error.clone().unwrap());
        now = next;
    }
    env.send(&sender, now).await;
    env.send(&sender, after(48 * HOUR)).await; // nothing left

    assert_eq!(errors, ["HTTP 500", "HTTP 302", "HTTP 429"]);
    for (wait, expected) in waits.iter().zip([5, 300, 1800]) {
        assert!((expected..expected + 5).contains(wait), "{waits:?}");
    }
    let delivery = &env.deliveries().await[0];
    assert_eq!((delivery.status.as_str(), delivery.attempts), ("sent", 4));
    assert_eq!(delivery.last_error, None);
    assert_eq!(elsewhere.connections(), 0, "redirects are not followed");

    let requests = receiver.all();
    assert_eq!(requests.len(), 4);
    for request in &requests {
        assert!(request.head.starts_with("POST /hook/secret-path HTTP/1.1"));
        assert_eq!(request.header("content-type"), "application/json");
        assert_eq!(request.header("webhook-id"), delivery.id);
        assert_eq!(request.body, requests[0].body);
        let mut mac = Hmac::<Sha256>::new_from_slice(&KEY).unwrap();
        let time = request.header("webhook-timestamp");
        mac.update(format!("{}.{time}.{}", delivery.id, request.body).as_bytes());
        let signature = request.header("webhook-signature").strip_prefix("v1,");
        mac.verify_slice(&BASE64.decode(signature.unwrap()).unwrap())
            .expect("the signature must match the raw body");
    }
    assert_eq!(
        requests[3].header("webhook-timestamp"),
        now.as_second().to_string()
    );
    let body: serde_json::Value = serde_json::from_str(&requests[0].body).unwrap();
    let run = &env.fires("s").await[0];
    assert_eq!(
        body,
        serde_json::json!({
            "type": "schedule.failed",
            "timestamp": format_time(after(10)),
            "data": {
                "scheduleId": "s", "scheduleName": "s", "fireId": run.id,
                "scheduledFor": format_time(t0()), "status": "failed", "errorCode": "RUN_FAILED",
                "failedRuns": [{
                    "kind": "sync", "runId": run.runs[0].id, "targetName": "p1",
                    "error": "the database reported an error",
                }],
            },
        })
    );
}

#[tokio::test]
async fn ac_11_retry_after_and_the_last_attempt() {
    let receiver = Receiver::new(
        "127.0.0.1",
        vec![
            "429 Too Many Requests\r\nretry-after: 120".into(),
            "503 Service Unavailable".into(),
        ],
    )
    .await;
    let env = Env::new().await;
    let sender = sender(Some("127.0.0.1"));
    env.one_alert(&sender, &receiver.url()).await;

    let mut now = after(20);
    let mut waits = Vec::new();
    for _ in 0..5 {
        env.send(&sender, now).await;
        let next = env.next_attempt().await;
        waits.push(next.as_second() - now.as_second());
        now = next;
    }
    for (wait, expected) in waits.iter().zip([120, 300, 1800, 7200, 18000]) {
        assert!((expected..expected + 5).contains(wait), "{waits:?}");
    }
    env.send(&sender, now).await;
    env.send(&sender, after(100 * HOUR)).await;
    let delivery = &env.deliveries().await[0];
    assert_eq!((delivery.status.as_str(), delivery.attempts), ("failed", 6));
    assert_eq!(receiver.all().len(), 6);
}

/// A process that stops during an attempt neither loses the alert nor gives it
/// a new ID, and two processes do not send it twice.
#[tokio::test]
async fn an_interrupted_attempt_is_repeated_with_the_same_id() {
    let receiver = Receiver::ok().await;
    let env = Env::new().await;
    let sender = sender(Some("127.0.0.1"));
    env.one_alert(&sender, &receiver.url()).await;

    let claimed = env
        .store
        .claim_due_alerts(&format_time(after(20)))
        .await
        .unwrap();
    assert_eq!(claimed.len(), 1); // and then the process stops
    env.send(&sender, after(30)).await;
    assert!(receiver.all().is_empty(), "another process still sends it");
    env.send(&sender, after(81)).await;
    assert_eq!(receiver.all()[0].header("webhook-id"), claimed[0].id);
    assert_eq!(env.deliveries().await[0].status, "sent");

    // The late answer of the first attempt changes nothing.
    let late = calma_store::AlertResult::Failed { error: "x".into() };
    env.store
        .finish_alert_attempt(&claimed[0].id, 1, &late, T0)
        .await
        .unwrap();
    assert_eq!(env.deliveries().await[0].status, "sent");
}

#[tokio::test]
async fn ac_12_private_addresses_are_never_contacted() {
    let private = Receiver::ok().await;
    let port = private.address.port();
    let url = format!("https://hooks.example.com:{port}/x");
    for answers in [["93.184.216.34", "127.0.0.1"], ["::ffff:127.0.0.1", "::1"]] {
        let env = Env::new().await;
        let sender = sender(None).with_dns(FakeDns::new(&[&answers]));
        env.one_alert(&sender, &url).await;
        env.send(&sender, after(20)).await;
        let delivery = env.deliveries().await.remove(0);
        assert_eq!(delivery.attempts, 1);
        assert_eq!(
            delivery.last_error.as_deref(),
            Some("destination not allowed")
        );
    }

    // The first attempt reaches an allowed address, then the name moves.
    let allowed = Receiver::new("127.0.0.2", vec!["200 OK".into()]).await;
    let env = Env::new().await;
    let sender =
        sender(Some("127.0.0.2")).with_dns(FakeDns::new(&[&["127.0.0.2"], &["127.0.0.1"]]));
    let url = format!("https://hooks.example.com:{}/x", allowed.address.port());
    env.one_alert(&sender, &url).await;
    env.send(&sender, after(20)).await;
    assert_eq!(allowed.connections(), 1);
    let error = env.deliveries().await[0].last_error.clone();
    assert_eq!(error.as_deref(), Some("the connection failed")); // no TLS there
    let next = env.next_attempt().await;
    env.send(&sender, next).await;
    let error = env.deliveries().await[0].last_error.clone();
    assert_eq!(error.as_deref(), Some("destination not allowed"));
    assert_eq!((allowed.connections(), private.connections()), (1, 0));
}

/// EC-7: the alert waits for the next attempt, and the fire is not affected.
#[tokio::test]
async fn ec_07_a_receiver_that_is_down_only_delays_the_alert() {
    let nobody = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap()
    };
    for (url, dns, expected) in [
        (
            format!("http://{nobody}/x"),
            FakeDns::new(&[&["127.0.0.1"]]),
            "the connection failed",
        ),
        (
            "https://nowhere.example.com/x".to_string(),
            FakeDns::new(&[&[]]),
            "the host name could not be resolved",
        ),
    ] {
        let env = Env::new().await;
        let sender = sender(Some("127.0.0.1")).with_dns(dns);
        env.one_alert(&sender, &url).await;
        env.send(&sender, after(20)).await;
        let delivery = env.deliveries().await.remove(0);
        assert_eq!(
            (delivery.status.as_str(), delivery.attempts),
            ("pending", 1)
        );
        assert_eq!(delivery.last_error.as_deref(), Some(expected));
        assert_eq!(env.statuses("s").await, ["failed"]);
    }
}

#[tokio::test]
async fn ec_08_a_changed_master_key_ends_the_delivery() {
    let env = Env::new().await;
    env.one_alert(&sender(None), "https://example.com/x").await;
    let other_key = AlertSender::new(Arc::new(SecretCipher::from_key_bytes([8; 32])), None);
    env.send(&other_key, after(20)).await;
    let delivery = env.deliveries().await.remove(0);
    assert_eq!((delivery.status.as_str(), delivery.attempts), ("failed", 1));
    assert_eq!(
        delivery.last_error.as_deref(),
        Some("SECRET_DECRYPTION_FAILED")
    );
}

#[tokio::test]
async fn ac_17_old_deliveries_are_deleted() {
    let env = Env::new().await;
    let sender = sender(None);
    env.schedule("s", "0 0 * * *", &["p1"], false).await;
    env.destination(&sender, "hook", "webhook", "https://example.com/x")
        .await;
    let now = after(200 * 24 * HOUR);
    for (id, age, status) in [
        ("old-sent", 91 * 24, "sent"),
        ("old-failed", 91 * 24, "failed"),
        ("89-days", 89 * 24, "sent"),
        ("hour", 1, "sent"),
    ] {
        let at = format_time(now - jiff::SignedDuration::from_hours(age));
        sqlx::query(
            "INSERT INTO schedule_fires
                 (id, schedule_id, scheduled_for, trigger_kind, triggered_by, status,
                  targets_json, created_at, finished_at)
             VALUES (?1, 's', ?1, 'cron', 'bob', 'failed', '{\"syncPipelineIds\":[],\"dbt\":null}',
                     ?2, ?2)",
        )
        .bind(id)
        .bind(&at)
        .execute(env.store.pool())
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO alert_deliveries
                 (id, fire_id, destination_id, event, payload_json, status, attempts,
                  next_attempt_at, created_at, finished_at)
             VALUES (?1, ?1, 'hook', 'failed', '{}', ?2, 1, ?3, ?3, ?3)",
        )
        .bind(id)
        .bind(status)
        .bind(&at)
        .execute(env.store.pool())
        .await
        .unwrap();
    }
    env.send(&sender, now).await;
    let kept: Vec<String> = env.deliveries().await.into_iter().map(|d| d.id).collect();
    assert_eq!(kept, ["89-days", "hour"]);
    assert_eq!(env.fires("s").await.len(), 4);
}

#[tokio::test]
async fn at_most_ten_destinations_and_unique_names() {
    let env = Env::new().await;
    let sender = sender(None);
    for i in 0..10 {
        env.destination(
            &sender,
            &format!("d{i}"),
            "webhook",
            "https://example.com/x",
        )
        .await;
    }
    let mut one = env
        .store
        .get_alert_destination("d0")
        .await
        .unwrap()
        .unwrap();
    one.id = "d10".into();
    one.name = "d10".into();
    let err = env
        .store
        .create_alert_destination(&one, "ann")
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
    one.id = "d1".into();
    one.name = "d0".into();
    let err = env
        .store
        .update_alert_destination(&one, "ann")
        .await
        .unwrap_err();
    assert_eq!(err.code, ErrorCode::Conflict);
}
