use std::collections::HashMap;
use std::net::IpAddr;
#[cfg(unix)]
use std::os::unix::fs::PermissionsExt;

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine;
use calma_core::{
    ApiError, AppConfig, EnvMode, ErrorCode, HostAllowlist, SecretCipher, SecretString,
};
use sha2::{Digest, Sha256};
use tempfile::TempDir;

const SAMPLE_KEY_HEX: &str = "000102030405060708090a0b0c0d0e0f101112131415161718191a1b1c1d1e1f";

fn base_prod_env() -> HashMap<String, String> {
    HashMap::from([
        ("CALMA_ENV".to_string(), "production".to_string()),
        ("CALMA_MASTER_KEY".to_string(), SAMPLE_KEY_HEX.to_string()),
        (
            "CALMA_CONNECTOR_HOST_ALLOWLIST".to_string(),
            "10.0.0.0/8,db.internal".to_string(),
        ),
    ])
}

#[test]
fn prod_rejects_missing_or_short_master_key() {
    // Missing
    let mut env = base_prod_env();
    env.remove("CALMA_MASTER_KEY");
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(
        err.contains("CALMA_MASTER_KEY"),
        "expected error mentioning CALMA_MASTER_KEY, got: {err}"
    );

    // Empty
    let mut env = base_prod_env();
    env.insert("CALMA_MASTER_KEY".to_string(), "   ".to_string());
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_MASTER_KEY"), "got: {err}");

    // 16-byte hex
    let mut env = base_prod_env();
    env.insert(
        "CALMA_MASTER_KEY".to_string(),
        "000102030405060708090a0b0c0d0e0f".to_string(),
    );
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_MASTER_KEY"), "got: {err}");

    // 16-byte base64
    let short_b64 = BASE64.encode([0xabu8; 16]);
    let mut env = base_prod_env();
    env.insert("CALMA_MASTER_KEY".to_string(), short_b64);
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_MASTER_KEY"), "got: {err}");
    assert!(
        !err.contains(&BASE64.encode([0xabu8; 16])),
        "error must not echo key material"
    );

    // Invalid non-hex/non-base64
    let bad_key = "not-a-valid-key!!!";
    let mut env = base_prod_env();
    env.insert("CALMA_MASTER_KEY".to_string(), bad_key.to_string());
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_MASTER_KEY"), "got: {err}");
    assert!(!err.contains(bad_key), "error must not echo key material");
}

#[test]
fn prod_rejects_missing_empty_or_malformed_allowlist() {
    // Unset
    let mut env = base_prod_env();
    env.remove("CALMA_CONNECTOR_HOST_ALLOWLIST");
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_CONNECTOR_HOST_ALLOWLIST"), "got: {err}");

    for bad in [
        "",
        "   ",
        ", ,",
        "10.0.0.1/99",
        "10.0.0.0/8, ,db.internal",
        "10.0.0.0/8,",
        "999.0.0.1",
        "http://db.internal:5432",
        "*.internal",
        "-bad.host",
    ] {
        let mut env = base_prod_env();
        env.insert(
            "CALMA_CONNECTOR_HOST_ALLOWLIST".to_string(),
            bad.to_string(),
        );
        let err = AppConfig::from_env_map(&env)
            .expect_err(&format!("expected allowlist {bad:?} to fail closed"));
        assert!(
            err.contains("CALMA_CONNECTOR_HOST_ALLOWLIST"),
            "for {bad:?}, got: {err}"
        );
    }

    // `Spec 03 FR-17`: optional, but a wrong value names its own variable.
    let mut env = base_prod_env();
    let config = AppConfig::from_env_map(&env).unwrap();
    assert!(config.alert_host_allowlist.is_none());
    env.insert("CALMA_ALERT_HOST_ALLOWLIST".into(), "10.0.0.1/99".into());
    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(err.contains("CALMA_ALERT_HOST_ALLOWLIST"), "got: {err}");
}

#[test]
fn host_allowlist_matches_cidr_ip_and_hostname() {
    let allowlist = HostAllowlist::parse("10.20.0.0/16, 192.168.1.5, DB.Internal").unwrap();

    assert!(allowlist.allows_ip("10.20.30.40".parse::<IpAddr>().unwrap()));
    assert!(allowlist.allows_ip("192.168.1.5".parse::<IpAddr>().unwrap()));
    assert!(!allowlist.allows_ip("127.0.0.1".parse::<IpAddr>().unwrap()));
    assert!(!allowlist.allows_ip("10.21.0.1".parse::<IpAddr>().unwrap()));

    assert!(allowlist.allows_host("db.internal"));
    assert!(allowlist.allows_host("  DB.INTERNAL "));
    assert!(allowlist.allows_host("10.20.0.9"));
    assert!(!allowlist.allows_host("evil.example.com"));
    assert!(!allowlist.allows_host("127.0.0.1"));
}

#[test]
fn dev_generates_master_key_file_with_0600_mode() {
    let dir = TempDir::new().unwrap();
    let env = HashMap::from([
        ("CALMA_ENV".to_string(), "development".to_string()),
        (
            "CALMA_DATA_DIR".to_string(),
            dir.path().to_string_lossy().to_string(),
        ),
    ]);

    let cfg1 = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(cfg1.env, EnvMode::Development);
    assert!(cfg1.host_allowlist.is_none());

    let key_path = dir.path().join("master.key");
    assert!(key_path.exists(), "expected master.key to be created");

    #[cfg(unix)]
    {
        let mode = std::fs::metadata(&key_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600, "expected mode 0600, got {mode:o}");
    }

    let cfg2 = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(cfg1.master_key, cfg2.master_key);
    assert_ne!(cfg1.master_key, [0u8; 32]);
}

#[test]
fn master_key_parses_both_hex_and_base64() {
    let key_bytes = hex::decode(SAMPLE_KEY_HEX).unwrap();
    let key_b64 = BASE64.encode(&key_bytes);
    assert_eq!(key_b64.len(), 44);

    let mut hex_env = base_prod_env();
    hex_env.insert("CALMA_MASTER_KEY".to_string(), SAMPLE_KEY_HEX.to_string());
    let hex_cfg = AppConfig::from_env_map(&hex_env).unwrap();

    let mut b64_env = base_prod_env();
    b64_env.insert("CALMA_MASTER_KEY".to_string(), key_b64);
    let b64_cfg = AppConfig::from_env_map(&b64_env).unwrap();

    assert_eq!(hex_cfg.master_key, b64_cfg.master_key);
    assert_eq!(hex_cfg.env, EnvMode::Production);

    let expected_key_id = hex::encode(&Sha256::digest(hex_cfg.master_key)[..8]);
    assert_eq!(expected_key_id.len(), 16);
    assert_eq!(
        SecretCipher::from_key_bytes(hex_cfg.master_key).key_id(),
        expected_key_id
    );
    assert_eq!(
        SecretCipher::from_key_bytes(b64_cfg.master_key).key_id(),
        expected_key_id
    );
}

#[test]
fn aes_gcm_roundtrip_random_nonce_and_aad_binding() {
    let key: [u8; 32] = hex::decode(SAMPLE_KEY_HEX).unwrap().try_into().unwrap();
    let cipher = SecretCipher::from_key_bytes(key);
    let plaintext = "s3cr3t-pg-pass";

    let enc1 = cipher.encrypt("conn-1", plaintext).unwrap();
    let enc2 = cipher.encrypt("conn-1", plaintext).unwrap();

    assert_eq!(enc1.nonce.len(), 12);
    assert_eq!(enc2.nonce.len(), 12);
    assert_ne!(enc1.nonce, enc2.nonce, "nonces must be random per record");
    assert_ne!(enc1.ciphertext, enc2.ciphertext);
    assert_eq!(enc1.key_id, cipher.key_id());

    let dec = cipher.decrypt("conn-1", &enc1).unwrap();
    assert_eq!(dec.expose(), plaintext);

    // Cross-row AAD swap must fail closed without leaking plaintext
    let err = cipher.decrypt("conn-2", &enc1).unwrap_err();
    assert_eq!(err.code, ErrorCode::SecretDecryptionFailed);
    assert_eq!(err.status, 500);
    assert!(!err.message.contains(plaintext));
    assert!(!format!("{err:?}").contains(plaintext));
}

#[test]
fn wrong_key_returns_secret_decryption_failed_without_leak() {
    let key1: [u8; 32] = [0x11u8; 32];
    let key2: [u8; 32] = [0x22u8; 32];
    let key1_hex = hex::encode(key1);
    let key2_hex = hex::encode(key2);
    let plaintext = "super-sensitive-db-password";

    let enc = SecretCipher::from_key_bytes(key1)
        .encrypt("conn-abc", plaintext)
        .unwrap();
    let err = SecretCipher::from_key_bytes(key2)
        .decrypt("conn-abc", &enc)
        .unwrap_err();

    assert_eq!(err.code, ErrorCode::SecretDecryptionFailed);
    assert_eq!(err.status, 500);

    let dbg = format!("{err:?}");
    let disp = format!("{err}");
    for hay in [&dbg, &disp] {
        assert!(!hay.contains(plaintext), "leaked plaintext in {hay}");
        assert!(!hay.contains(&key1_hex), "leaked key1 in {hay}");
        assert!(!hay.contains(&key2_hex), "leaked key2 in {hay}");
    }
    let enc_dbg = format!("{enc:?}");
    let ct_hex = hex::encode(&enc.ciphertext);
    assert!(!enc_dbg.contains(&ct_hex), "leaked ciphertext in {enc_dbg}");
}

#[test]
fn secret_string_redacts_in_debug_and_display() {
    let secret = SecretString::new("top-secret");
    assert_eq!(format!("{secret:?} {secret}"), "[REDACTED] [REDACTED]");
    assert_eq!(secret.expose(), "top-secret");

    let mut env = base_prod_env();
    env.insert(
        "CALMA_BOOTSTRAP_TOKEN".to_string(),
        "boot-secret-999".to_string(),
    );
    let cfg = AppConfig::from_env_map(&env).unwrap();
    let cfg_dbg = format!("{cfg:?}");
    assert!(
        !cfg_dbg.contains(SAMPLE_KEY_HEX),
        "leaked master key in AppConfig Debug"
    );
    assert!(
        !cfg_dbg.contains("boot-secret-999"),
        "leaked bootstrap token in AppConfig Debug"
    );
}

#[test]
fn error_code_and_api_error_serialize_to_spec_envelope() {
    let cases = [
        (ErrorCode::Unauthorized, "UNAUTHORIZED"),
        (ErrorCode::Forbidden, "FORBIDDEN"),
        (ErrorCode::NotFound, "NOT_FOUND"),
        (ErrorCode::Conflict, "CONFLICT"),
        (ErrorCode::HeadMoved, "HEAD_MOVED"),
        (ErrorCode::SyncAlreadyRunning, "SYNC_ALREADY_RUNNING"),
        (ErrorCode::ValidationError, "VALIDATION_ERROR"),
        (ErrorCode::QueryNotReadOnly, "QUERY_NOT_READ_ONLY"),
        (ErrorCode::QueryTimeout, "QUERY_TIMEOUT"),
        (ErrorCode::ByteLimitExceeded, "BYTE_LIMIT_EXCEEDED"),
        (
            ErrorCode::SecretDecryptionFailed,
            "SECRET_DECRYPTION_FAILED",
        ),
        (ErrorCode::SchemaDrift, "SCHEMA_DRIFT"),
        (ErrorCode::RateLimited, "RATE_LIMITED"),
        (ErrorCode::UpstreamError, "UPSTREAM_ERROR"),
        (ErrorCode::NotImplemented, "NOT_IMPLEMENTED"),
        (ErrorCode::MethodNotAllowed, "METHOD_NOT_ALLOWED"),
        (ErrorCode::InternalError, "INTERNAL_ERROR"),
    ];
    for (variant, expected) in cases {
        let json = serde_json::to_value(variant).unwrap();
        assert_eq!(json, serde_json::json!(expected));
    }

    let err_no_details = ApiError::new(404, ErrorCode::NotFound, "resource missing");
    assert_eq!(
        serde_json::to_value(&err_no_details).unwrap(),
        serde_json::json!({
            "error": {
                "code": "NOT_FOUND",
                "message": "resource missing"
            }
        })
    );

    let err_with_details = ApiError::new(409, ErrorCode::HeadMoved, "branch head moved")
        .with_details(serde_json::json!({ "conflicts": ["chart-a"] }));
    assert_eq!(
        serde_json::to_value(&err_with_details).unwrap(),
        serde_json::json!({
            "error": {
                "code": "HEAD_MOVED",
                "message": "branch head moved",
                "details": { "conflicts": ["chart-a"] }
            }
        })
    );
}

// ---------------------------------------------------------------------------
// Milestone M2: the safety caps of the query plane (NFR-4) and the upload
// ceiling (FR-8).
// ---------------------------------------------------------------------------

#[test]
fn query_caps_are_clamped_to_the_hard_ceilings() {
    let mut env = base_prod_env();
    env.insert("CALMA_QUERY_TIMEOUT_MS".to_string(), "999999".to_string());
    env.insert("CALMA_QUERY_MAX_ROWS".to_string(), "1000000".to_string());
    env.insert("CALMA_QUERY_MAX_BYTES".to_string(), "999999999".to_string());

    let config = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(config.query_caps.timeout_ms, 60_000, "NFR-4 ceiling");
    assert_eq!(config.query_caps.max_rows, 50_000, "NFR-4 ceiling");
    assert_eq!(config.query_caps.max_bytes, 20_971_520, "NFR-4 ceiling");
}

#[test]
fn query_caps_may_be_lowered_but_the_defaults_are_bounded() {
    let mut env = base_prod_env();
    env.insert("CALMA_QUERY_TIMEOUT_MS".to_string(), "1500".to_string());
    env.insert("CALMA_QUERY_MAX_ROWS".to_string(), "10".to_string());

    let config = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(config.query_caps.timeout_ms, 1_500);
    assert_eq!(config.query_caps.max_rows, 10);

    // The defaults are below every ceiling.
    let config = AppConfig::from_env_map(&base_prod_env()).unwrap();
    assert!(config.query_caps.timeout_ms <= 60_000);
    assert!(config.query_caps.max_rows <= 50_000);
    assert!(config.query_caps.max_bytes <= 20_971_520);
}

#[test]
fn a_malformed_cap_is_rejected_with_a_named_error() {
    let mut env = base_prod_env();
    env.insert("CALMA_QUERY_MAX_ROWS".to_string(), "many".to_string());

    let err = AppConfig::from_env_map(&env).unwrap_err();
    assert!(
        err.contains("CALMA_QUERY_MAX_ROWS"),
        "expected error mentioning CALMA_QUERY_MAX_ROWS, got: {err}"
    );
}

#[test]
fn the_upload_ceiling_defaults_to_200_mb_and_is_configurable() {
    let config = AppConfig::from_env_map(&base_prod_env()).unwrap();
    assert_eq!(config.max_upload_bytes, 209_715_200, "FR-8 default");

    let mut env = base_prod_env();
    env.insert("CALMA_MAX_UPLOAD_BYTES".to_string(), "1024".to_string());
    let config = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(config.max_upload_bytes, 1024);
}

// ---------------------------------------------------------------------------
// Spec 02 M1: dbt runtime & project root configuration + ErrorCode variants.
// ---------------------------------------------------------------------------

#[test]
fn spec02_dbt_config_env_vars_parse_and_validate() {
    let mut env = base_prod_env();
    env.insert(
        "CALMA_DBT_PROJECTS_ROOT".to_string(),
        " /srv/dbt ".to_string(),
    );
    env.insert(
        "CALMA_PYTHON".to_string(),
        "/opt/calma/dbt-venv/bin/python".to_string(),
    );
    env.insert("CALMA_UV_BIN".to_string(), "/usr/local/bin/uv".to_string());
    env.insert(
        "CALMA_UV_FIND_LINKS".to_string(),
        "/opt/wheelhouse".to_string(),
    );
    env.insert("CALMA_DBT_OFFLINE".to_string(), "true".to_string());

    let config = AppConfig::from_env_map(&env).unwrap();
    assert_eq!(
        config.dbt_projects_root.as_deref(),
        Some(std::path::Path::new("/srv/dbt"))
    );
    assert_eq!(
        config.python_bin.as_deref(),
        Some(std::path::Path::new("/opt/calma/dbt-venv/bin/python"))
    );
    assert_eq!(
        config.uv_bin.as_deref(),
        Some(std::path::Path::new("/usr/local/bin/uv"))
    );
    assert_eq!(
        config.uv_find_links.as_deref(),
        Some(std::path::Path::new("/opt/wheelhouse"))
    );
    assert!(config.dbt_offline);

    let mut bad_env = base_prod_env();
    bad_env.insert("CALMA_DBT_OFFLINE".to_string(), "maybe".to_string());
    let err = AppConfig::from_env_map(&bad_env).unwrap_err();
    assert!(
        err.contains("CALMA_DBT_OFFLINE"),
        "expected error mentioning CALMA_DBT_OFFLINE, got: {err}"
    );
}

#[test]
fn spec02_error_codes_serialize_as_screaming_snake_case() {
    let cases = [
        (
            ErrorCode::DbtRuntimeUnavailable,
            "\"DBT_RUNTIME_UNAVAILABLE\"",
        ),
        (ErrorCode::DbtAlreadyRunning, "\"DBT_ALREADY_RUNNING\""),
        (ErrorCode::DbtRunTimeout, "\"DBT_RUN_TIMEOUT\""),
        (
            ErrorCode::UnsupportedDbtArtifactVersion,
            "\"UNSUPPORTED_DBT_ARTIFACT_VERSION\"",
        ),
    ];
    for (code, expected) in cases {
        let json = serde_json::to_string(&code).unwrap();
        assert_eq!(json, expected);
    }
}

#[test]
fn relative_data_dir_is_absolutized_for_child_processes() {
    // The dbt child runs with the project dir as cwd, so `./data` would not resolve.
    let mut env = base_prod_env();
    env.insert("CALMA_DATA_DIR".to_string(), "./data".to_string());
    assert!(AppConfig::from_env_map(&env)
        .unwrap()
        .data_dir
        .is_absolute());
    env.remove("CALMA_DATA_DIR");
    assert!(AppConfig::from_env_map(&env)
        .unwrap()
        .data_dir
        .is_absolute());
}
