//! Calma Spec 03 FR-11 — the class that a failed sync stores for the scheduler.
//!
//! A small listener sends the error messages that PostgreSQL sends while it
//! starts, is full, or rejects a password. The runs against real servers are in
//! `m3_sync_tests.rs`.

use std::sync::Arc;
use std::time::Duration;

use calma_core::{HostAllowlist, SecretCipher};
use calma_store::{SqliteStore, SyncRepo};
use calma_sync::{SyncWorker, WorkerConfig};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;

/// Answers every connection with one PostgreSQL error.
async fn postgres_that_says(code: &'static str) -> u16 {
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
                let fields = format!("SFATAL\0VFATAL\0C{code}\0Mrefused by the server\0\0");
                socket.write_u8(b'E').await.unwrap();
                socket.write_u32(fields.len() as u32 + 4).await.unwrap();
                socket.write_all(fields.as_bytes()).await.unwrap();
                break;
            }
        }
    });
    port
}

async fn class_of_a_sync_from(host: &str, username: &str, port: u16) -> (String, String) {
    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap(),
    );
    let cipher = SecretCipher::from_key_bytes([7; 32]);
    sqlx::query(
        "INSERT INTO users VALUES ('ann', 'a@example.com', 'Ann', 'h', 'admin', 0, 'T', 'T')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    for (id, kind) in [("pg", "postgres"), ("ch", "clickhouse")] {
        let secret = cipher.encrypt(id, "not-the-password").unwrap();
        sqlx::query(
            "INSERT INTO connectors
                 (id, name, type, host, port, database_name, username, password_ciphertext,
                  password_nonce, key_id, created_by, created_at, updated_at)
             VALUES (?1, ?1, ?2, ?7, ?3, 'app', ?8, ?4, ?5, ?6, 'ann', 'T', 'T')",
        )
        .bind(id)
        .bind(kind)
        .bind(i64::from(port))
        .bind(&secret.ciphertext)
        .bind(secret.nonce.to_vec())
        .bind(&secret.key_id)
        .bind(host)
        .bind(username)
        .execute(store.pool())
        .await
        .unwrap();
    }
    sqlx::query(
        "INSERT INTO sync_pipelines
             (id, name, source_connector_id, source_schema, source_table, target_connector_id,
              target_database, target_table, primary_key_json, mode, schema_policy, created_by,
              created_at, updated_at, owner_id)
             VALUES ('p1', 'orders', 'pg', 'public', 'orders', 'ch', 'analytics', 'orders',
                     '[\"id\"]', 'full_snapshot', 'pause_and_warn', 'ann', 'T', 'T', 'ann')",
    )
    .execute(store.pool())
    .await
    .unwrap();
    store
        .enqueue_sync_run("p1", "ann", "2027-01-04T00:00:00.000Z")
        .await
        .unwrap();

    let worker = SyncWorker::new(
        store.clone(),
        Arc::new(cipher),
        Some(HostAllowlist::parse("127.0.0.1").unwrap()),
        WorkerConfig::default(),
    );
    let (stop, stopped) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(async move { worker.run(stopped).await });
    let read = async {
        loop {
            let ended: Option<(String, String)> = sqlx::query_as(
                "SELECT error_class, error_summary FROM sync_runs WHERE status = 'failed'",
            )
            .fetch_optional(store.pool())
            .await
            .unwrap();
            if let Some(ended) = ended {
                return ended;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let ended = tokio::time::timeout(Duration::from_secs(20), read)
        .await
        .expect("the sync must fail");
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    ended
}

#[tokio::test]
async fn a_failed_sync_stores_what_the_scheduler_needs_to_know() {
    let nobody = {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        listener.local_addr().unwrap().port()
    };
    let local = "127.0.0.1";
    for (host, username, port, expected) in [
        (local, "calma", nobody, "transient"),
        ("nowhere.invalid", "calma", nobody, "transient"),
        // Settings that cannot work are not tried again.
        (local, "", nobody, "validation"),
        ("not a host", "calma", nobody, "validation"),
        (
            local,
            "calma",
            postgres_that_says("57P03").await,
            "transient",
        ), // starting up
        (
            local,
            "calma",
            postgres_that_says("53300").await,
            "transient",
        ), // too many connections
        (
            local,
            "calma",
            postgres_that_says("28P01").await,
            "authentication",
        ),
        (
            local,
            "calma",
            postgres_that_says("3D000").await,
            "upstream",
        ), // no such database
    ] {
        let (class, summary) = class_of_a_sync_from(host, username, port).await;
        assert_eq!(class, expected, "{host}: {summary}");
        assert!(!summary.contains("not-the-password"));
    }
}
