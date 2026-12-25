//! Calma Spec 01 — Milestone M1 store tests.
//!
//! Covers `FR-2` (SQLite WAL store), `EC-8` (busy lock contention pragmas),
//! `NFR-11` / `AC-1` (online backup) and Review Focus #5 (backup target safety).

use calma_core::ErrorCode;
use calma_store::{
    AuditEvent, AuditRepo, ConnectorRecord, ConnectorRepo, DiscoveredColumn, DiscoveredTable,
    Session, SessionRepo, SqliteStore, User, UserRepo, UserRole,
};
use tempfile::TempDir;

const T0: &str = "2026-12-20T00:00:00Z";
const T1: &str = "2026-12-20T01:00:00Z";

fn sample_user(id: &str, email: &str) -> User {
    User {
        id: id.to_string(),
        email: email.to_string(),
        name: "Ops Person".to_string(),
        password_hash: "$argon2id$v=19$m=19456,t=2,p=1$c2FsdA$hash".to_string(),
        role: UserRole::Admin,
        disabled: false,
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

fn sample_session(id: &str, user_id: &str) -> Session {
    Session {
        id: id.to_string(),
        user_id: user_id.to_string(),
        expires_at: T1.to_string(),
        created_at: T0.to_string(),
    }
}

fn sample_connector(id: &str, created_by: &str) -> ConnectorRecord {
    ConnectorRecord {
        id: id.to_string(),
        name: format!("connector-{id}"),
        connector_type: "postgres".to_string(),
        host: Some("db.internal".to_string()),
        port: Some(5432),
        database_name: Some("appdb".to_string()),
        schema_name: Some("public".to_string()),
        username: Some("calma".to_string()),
        password_ciphertext: Some(vec![0xde, 0xad, 0xbe, 0xef, 0x01]),
        password_nonce: Some(vec![
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b,
        ]),
        key_id: Some("0123456789abcdef".to_string()),
        tls: true,
        status: "connected".to_string(),
        last_error: None,
        last_tested_at: Some(T1.to_string()),
        created_by: created_by.to_string(),
        created_at: T0.to_string(),
        updated_at: T0.to_string(),
    }
}

async fn open_store(dir: &TempDir) -> SqliteStore {
    let db = dir.path().join("calma.db");
    SqliteStore::connect(&db).await.expect("store must open")
}

#[tokio::test]
async fn migrations_idempotent_and_wal_pragmas_enabled() {
    // FR-2 / EC-8: reopening the same file must succeed (migrations are idempotent)
    // and the WAL/foreign_keys/busy_timeout pragmas must be active.
    let dir = TempDir::new().unwrap();
    let db = dir.path().join("calma.db");

    let store = SqliteStore::connect(&db)
        .await
        .expect("first connect must succeed");
    let reopened = SqliteStore::connect(&db)
        .await
        .expect("second connect must succeed");

    let journal_mode: String = sqlx::query_scalar("PRAGMA journal_mode")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(
        journal_mode.to_ascii_lowercase(),
        "wal",
        "expected WAL journal mode, got {journal_mode:?}"
    );

    let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(foreign_keys, 1, "foreign_keys pragma must be ON");

    let busy_timeout: i64 = sqlx::query_scalar("PRAGMA busy_timeout")
        .fetch_one(reopened.pool())
        .await
        .unwrap();
    assert_eq!(busy_timeout, 5000, "busy_timeout must be 5000 ms");

    store.ping().await.expect("ping must succeed");
    reopened.ping().await.expect("ping must succeed");

    store.close().await;
    reopened.close().await;
}

#[tokio::test]
async fn user_session_cascade_and_revoke_all() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    let user = sample_user("user-1", "ops@example.com");
    store
        .create_user(&user)
        .await
        .expect("user must be created");

    store
        .create_session(&sample_session("sess-1", "user-1"))
        .await
        .expect("session 1 must be created");
    store
        .create_session(&sample_session("sess-2", "user-1"))
        .await
        .expect("session 2 must be created");

    // Revoking all sessions of a user deletes every one of them.
    let revoked = store
        .revoke_user_sessions("user-1")
        .await
        .expect("revoke must succeed");
    assert_eq!(revoked, 2, "both sessions must be revoked");
    assert!(store
        .get_session("sess-1")
        .await
        .expect("lookup must succeed")
        .is_none());
    assert!(store
        .get_session("sess-2")
        .await
        .expect("lookup must succeed")
        .is_none());

    // Deleting a user cascades to its sessions (FK ON DELETE CASCADE).
    let user2 = sample_user("user-2", "viewer@example.com");
    store
        .create_user(&user2)
        .await
        .expect("user 2 must be created");
    store
        .create_session(&sample_session("sess-3", "user-2"))
        .await
        .expect("session 3 must be created");

    assert!(store
        .delete_user("user-2")
        .await
        .expect("delete must succeed"));
    assert!(
        store
            .get_session("sess-3")
            .await
            .expect("lookup must succeed")
            .is_none(),
        "session must be cascaded away with its user"
    );
    assert!(store
        .get_user_by_id("user-2")
        .await
        .expect("lookup must succeed")
        .is_none());

    store.close().await;
}

#[tokio::test]
async fn connector_stores_ciphertext_nonce_and_key_id() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    let user = sample_user("user-1", "ops@example.com");
    store
        .create_user(&user)
        .await
        .expect("user must be created");

    let connector = sample_connector("conn-1", "user-1");
    store
        .create_connector(&connector)
        .await
        .expect("connector must be created");

    let listed = store.list_connectors().await.expect("list must succeed");
    assert_eq!(listed.len(), 1);
    let found = &listed[0];
    assert_eq!(found.id, "conn-1");
    assert_eq!(found.connector_type, "postgres");
    assert_eq!(
        found.password_ciphertext.as_deref(),
        Some(&[0xde, 0xad, 0xbe, 0xef, 0x01][..]),
        "ciphertext must round-trip unchanged"
    );
    let nonce = found
        .password_nonce
        .as_deref()
        .expect("nonce must be present");
    assert_eq!(nonce.len(), 12, "nonce must be 12 bytes");
    assert_eq!(
        found.key_id.as_deref(),
        Some("0123456789abcdef"),
        "key_id must round-trip unchanged"
    );

    store.close().await;
}

#[tokio::test]
async fn online_backup_vacuum_into_passes_integrity_check() {
    // NFR-11 / AC-1 / Review Focus #5
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    let user = sample_user("user-1", "ops@example.com");
    store
        .create_user(&user)
        .await
        .expect("user must be created");
    store
        .insert_audit_event(&AuditEvent {
            id: "audit-1".to_string(),
            actor_id: Some("user-1".to_string()),
            action: "auth.login".to_string(),
            target_type: "user".to_string(),
            target_id: Some("user-1".to_string()),
            details_json: Some("{\"result\":\"ok\"}".to_string()),
            created_at: T0.to_string(),
        })
        .await
        .expect("audit event must be inserted");

    let dest = dir.path().join("backup").join("calma-backup.db");
    store.backup_to(&dest).await.expect("backup must succeed");
    assert!(dest.exists(), "backup file must exist");

    let backup = sqlx::SqlitePool::connect(&format!("sqlite://{}", dest.display()))
        .await
        .expect("backup must be a readable sqlite database");
    let integrity: String = sqlx::query_scalar("PRAGMA integrity_check")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(integrity, "ok", "backup must pass integrity_check");

    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM users")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(users, 1, "all rows must be readable from the backup");
    let audits: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM audit_events")
        .fetch_one(&backup)
        .await
        .unwrap();
    assert_eq!(audits, 1, "audit events must be readable from the backup");
    backup.close().await;

    // Review Focus #5: refuse to overwrite an existing target file.
    // The destination is seeded with a distinctive sentinel so that a rewrite
    // of the same length is still detected (byte-for-byte comparison).
    let sentinel = b"DO-NOT-OVERWRITE-THIS-BACKUP-SENTINEL";
    std::fs::write(&dest, sentinel).expect("sentinel must be written to the target");
    let bytes_before = std::fs::read(&dest).expect("target bytes must be readable");
    assert_eq!(
        bytes_before.as_slice(),
        sentinel,
        "sentinel must be in place before the second backup"
    );

    let err = store
        .backup_to(&dest)
        .await
        .expect_err("backup onto an existing file must fail");
    assert_eq!(
        err.code,
        ErrorCode::ValidationError,
        "expected ValidationError, got {err:?}"
    );
    let bytes_after = std::fs::read(&dest).expect("target bytes must be readable");
    assert_eq!(
        bytes_after, bytes_before,
        "existing backup file must not be overwritten"
    );
    assert_eq!(
        bytes_after.as_slice(),
        sentinel,
        "existing backup file must keep its original content"
    );

    store.close().await;
}

#[tokio::test]
async fn check_constraint_violation_maps_to_validation_error() {
    // A CHECK violation (e.g. `connectors.type` outside the allowed domain) is
    // caller input, so it must surface as a 400 ValidationError and never as a
    // 500 UpstreamError.
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    let user = sample_user("user-1", "ops@example.com");
    store
        .create_user(&user)
        .await
        .expect("user must be created");

    let mut connector = sample_connector("conn-1", "user-1");
    connector.connector_type = "mysql".to_string();

    let err = store
        .create_connector(&connector)
        .await
        .expect_err("a connector with an unsupported type must be rejected");
    assert_eq!(
        err.code,
        ErrorCode::ValidationError,
        "expected ValidationError, got {err:?}"
    );
    assert_eq!(err.status, 400, "expected HTTP 400, got {err:?}");
    assert!(
        store
            .list_connectors()
            .await
            .expect("list must succeed")
            .is_empty(),
        "the rejected connector must not be stored"
    );

    store.close().await;
}

#[tokio::test]
async fn discovered_tables_are_replaced_listed_and_toggled() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    let user = sample_user("user-1", "ops@example.com");
    store
        .create_user(&user)
        .await
        .expect("user must be created");
    let connector = sample_connector("conn-1", "user-1");
    store
        .create_connector(&connector)
        .await
        .expect("connector must be created");

    let table = DiscoveredTable {
        id: "table-1".to_string(),
        connector_id: "conn-1".to_string(),
        schema_name: "public".to_string(),
        name: "orders".to_string(),
        table_type: "table".to_string(),
        file_path: None,
        is_queryable: true,
        row_count: Some(42),
        columns: vec![DiscoveredColumn {
            name: "id".to_string(),
            data_type: "integer".to_string(),
            nullable: false,
            is_primary_key: true,
        }],
        updated_at: T1.to_string(),
    };

    store
        .replace_discovered_tables("conn-1", std::slice::from_ref(&table))
        .await
        .expect("the tables must be stored");

    let listed = store
        .list_discovered_tables("conn-1")
        .await
        .expect("the tables must be readable");
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "orders");
    assert_eq!(listed[0].row_count, Some(42));
    assert_eq!(listed[0].columns.len(), 1);
    assert_eq!(listed[0].columns[0].name, "id");
    assert!(listed[0].columns[0].is_primary_key);
    assert!(listed[0].is_queryable);

    // The toggle flips the flag (FR-10).
    assert!(store
        .set_table_queryable("conn-1", "table-1", false, "user-1")
        .await
        .expect("the toggle must succeed"));
    let listed = store.list_discovered_tables("conn-1").await.unwrap();
    assert!(!listed[0].is_queryable);

    // An unknown table is reported, not silently ignored.
    assert!(!store
        .set_table_queryable("conn-1", "table-does-not-exist", true, "user-1")
        .await
        .unwrap());

    // A second discovery replaces the first one atomically.
    let renamed = DiscoveredTable {
        id: "table-2".to_string(),
        name: "events".to_string(),
        schema_name: "analytics".to_string(),
        ..table.clone()
    };
    store
        .replace_discovered_tables("conn-1", std::slice::from_ref(&renamed))
        .await
        .expect("the tables must be replaced");
    let listed = store.list_discovered_tables("conn-1").await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].name, "events");

    // The tables of one connector never leak into another one.
    let other = sample_connector("conn-2", "user-1");
    store
        .create_connector(&other)
        .await
        .expect("the second connector must be created");
    assert!(store
        .list_discovered_tables("conn-2")
        .await
        .unwrap()
        .is_empty());

    store.close().await;
}

#[tokio::test]
async fn the_user_list_is_paged() {
    let dir = TempDir::new().unwrap();
    let store = open_store(&dir).await;

    for index in 0..5 {
        let user = sample_user(&format!("user-{index}"), &format!("ops{index}@example.com"));
        store
            .create_user(&user)
            .await
            .expect("user must be created");
    }

    let all = store.list_users(None, 0).await.unwrap();
    assert_eq!(all.len(), 5);

    let first_page = store.list_users(Some(2), 0).await.unwrap();
    assert_eq!(first_page.len(), 2);

    let second_page = store.list_users(Some(2), 2).await.unwrap();
    assert_eq!(second_page.len(), 2);
    assert_ne!(first_page[0].id, second_page[0].id);

    let tail = store.list_users(Some(2), 4).await.unwrap();
    assert_eq!(tail.len(), 1);

    // An offset without a limit is allowed as well.
    let tail = store.list_users(None, 3).await.unwrap();
    assert_eq!(tail.len(), 2);

    store.close().await;
}
