//! Calma Spec 01 — Milestone M2: the foundation of the connector crate.
//!
//! Covers the host allowlist at connect time (`FR-6`, `EC-13`) and the
//! secret handling of a connector (`FR-3`, `EC-2`, `NFR-1`).
//!
//! The tests are pure: no container, no network beyond the resolution of
//! `localhost` (`NFR-9` allows pure unit tests with fixtures).

use std::net::IpAddr;

use calma_connector::{decrypt_secret, ensure_host_allowed, every_address_allowed, EngineError};
use calma_core::{HostAllowlist, SecretCipher};
use calma_store::ConnectorRecord;

const MASTER_KEY: [u8; 32] = [0x11; 32];

fn sample_connector(id: &str) -> ConnectorRecord {
    ConnectorRecord {
        id: id.to_string(),
        name: format!("connector-{id}"),
        connector_type: "postgres".to_string(),
        host: Some("db.internal".to_string()),
        port: Some(5432),
        database_name: Some("appdb".to_string()),
        schema_name: Some("public".to_string()),
        username: Some("calma".to_string()),
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: true,
        status: "disconnected".to_string(),
        last_error: None,
        last_tested_at: None,
        created_by: "user-1".to_string(),
        created_at: "2026-12-21T00:00:00Z".to_string(),
        updated_at: "2026-12-21T00:00:00Z".to_string(),
    }
}

#[test]
fn every_resolved_address_must_be_allowed() {
    let allowlist = HostAllowlist::parse("10.0.0.0/8,db.internal").unwrap();

    assert!(every_address_allowed(
        &allowlist,
        &["10.1.2.3".parse::<IpAddr>().unwrap()]
    ));
    assert!(!every_address_allowed(
        &allowlist,
        &["127.0.0.1".parse::<IpAddr>().unwrap()]
    ));
    // A mix of allowed and forbidden addresses is refused (DNS rebinding).
    assert!(!every_address_allowed(
        &allowlist,
        &[
            "10.1.2.3".parse::<IpAddr>().unwrap(),
            "127.0.0.1".parse::<IpAddr>().unwrap(),
        ]
    ));
    // An empty address set is refused.
    assert!(!every_address_allowed(&allowlist, &[]));
}

#[tokio::test]
async fn a_host_outside_the_allowlist_is_refused_before_a_socket_is_opened() {
    let allowlist = HostAllowlist::parse("10.0.0.0/8").unwrap();

    // `localhost` resolves to 127.0.0.1, which the allowlist does not cover.
    let error = ensure_host_allowed(Some(&allowlist), "localhost", Some(5432))
        .await
        .expect_err("the host must be refused");
    assert!(
        matches!(error, EngineError::HostNotAllowed(_)),
        "unexpected error: {error:?}"
    );

    // An explicitly listed host name is accepted without a resolution.
    let allowlist = HostAllowlist::parse("db.internal").unwrap();
    ensure_host_allowed(Some(&allowlist), "db.internal", Some(5432))
        .await
        .expect("a listed host must be accepted");

    // Without an allowlist (development mode) every host is permitted.
    ensure_host_allowed(None, "anything.invalid", Some(5432))
        .await
        .expect("without an allowlist every host is permitted");

    // An empty host is refused.
    let error = ensure_host_allowed(Some(&allowlist), "  ", None)
        .await
        .expect_err("an empty host must be refused");
    assert!(matches!(error, EngineError::HostNotAllowed(_)));
}

#[test]
fn a_ciphertext_copied_to_another_row_cannot_be_decrypted() {
    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);
    let encrypted = cipher.encrypt("conn-1", "s3cr3t-pg-pass").unwrap();

    let mut owner = sample_connector("conn-1");
    owner.password_ciphertext = Some(encrypted.ciphertext.clone());
    owner.password_nonce = Some(encrypted.nonce.to_vec());
    owner.key_id = Some(encrypted.key_id.clone());

    let secret = decrypt_secret(&cipher, &owner).expect("the owner must decrypt its secret");
    assert_eq!(secret.expose(), "s3cr3t-pg-pass");

    // The same ciphertext in another row must not decrypt: the connector id
    // is the associated data (FR-3).
    let mut other = sample_connector("conn-2");
    other.password_ciphertext = Some(encrypted.ciphertext);
    other.password_nonce = Some(encrypted.nonce.to_vec());
    other.key_id = Some(encrypted.key_id);

    let error = decrypt_secret(&cipher, &other).expect_err("the copy must not decrypt");
    assert!(
        matches!(error, EngineError::SecretDecryptionFailed),
        "unexpected error: {error:?}"
    );
}

#[test]
fn a_rotated_master_key_does_not_leak_anything() {
    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);
    let encrypted = cipher.encrypt("conn-1", "s3cr3t-pg-pass").unwrap();

    let mut connector = sample_connector("conn-1");
    connector.password_ciphertext = Some(encrypted.ciphertext);
    connector.password_nonce = Some(encrypted.nonce.to_vec());
    connector.key_id = Some(encrypted.key_id);

    let other_cipher = SecretCipher::from_key_bytes([0x22; 32]);
    let error = decrypt_secret(&other_cipher, &connector).expect_err("the key must not fit");
    match error {
        EngineError::SecretDecryptionFailed => {}
        other => panic!("unexpected error: {other:?}"),
    }
}

#[test]
fn a_connector_without_a_secret_yields_an_empty_secret() {
    let cipher = SecretCipher::from_key_bytes(MASTER_KEY);
    let connector = sample_connector("conn-1");

    let secret = decrypt_secret(&cipher, &connector).expect("no secret is not an error");
    assert_eq!(secret.expose(), "");
}
