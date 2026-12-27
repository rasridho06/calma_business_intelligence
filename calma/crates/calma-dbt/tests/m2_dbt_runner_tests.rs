//! Calma Spec 02 — Milestone M2 unit tests for `calma-dbt` runtime probe,
//! air-gapped `uv` provisioner, selector/profile/packages guards, bounded log
//! tail, and POSIX process-group isolation (`AC-1`, `AC-4`, `AC-5`, `AC-7`,
//! `EC-5`–`EC-8`, `EC-10`).

use std::path::PathBuf;
use std::time::Duration;

use calma_core::{AppConfig, EnvMode, ErrorCode, QueryCaps};
use calma_dbt::{
    acquire_venv_lock, check_packages_yml_policy, probe_dbt_runtime, render_ephemeral_profiles_yml,
    resolve_or_provision_runtime, run_dbt_subprocess, validate_dbt_selector, BoundedLogTail,
    CancelReason, DbtRuntimeMode, SubprocessOutcome, SubprocessSpec, MAX_LOG_TAIL_BYTES,
};
use calma_store::ConnectorRecord;
use tempfile::TempDir;
use tokio::sync::watch;

fn test_app_config(data_dir: PathBuf) -> AppConfig {
    AppConfig {
        env: EnvMode::Development,
        data_dir,
        port: 8080,
        master_key: [0x11; 32],
        host_allowlist: None,
        alert_host_allowlist: None,
        bootstrap_token: None,
        allowed_origins: vec![],
        session_ttl_secs: 3600,
        shutdown_timeout_secs: 15,
        query_caps: QueryCaps::new(30_000, 50_000, 20_971_520),
        max_upload_bytes: 52_428_800,
        dbt_projects_root: None,
        python_bin: None,
        uv_bin: None,
        uv_find_links: None,
        dbt_offline: false,
    }
}

fn sample_connector(connector_type: &str, host: &str, port: i64, tls: bool) -> ConnectorRecord {
    ConnectorRecord {
        id: "c1".into(),
        name: "wh".into(),
        connector_type: connector_type.into(),
        host: Some(host.into()),
        port: Some(port),
        database_name: Some("analytics".into()),
        schema_name: Some("public".into()),
        username: Some("dbt_user".into()),
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls,
        status: "connected".into(),
        last_error: None,
        last_tested_at: None,
        created_by: "u1".into(),
        created_at: "2026-12-22T00:00:00.000Z".into(),
        updated_at: "2026-12-22T00:00:00.000Z".into(),
    }
}

#[test]
fn selector_validation_rejects_flag_and_shell_injection() {
    assert_eq!(
        validate_dbt_selector(Some("stg_orders"), "select").unwrap(),
        Some("stg_orders".into())
    );
    assert_eq!(
        validate_dbt_selector(Some("+fct_sales+"), "select").unwrap(),
        Some("+fct_sales+".into())
    );
    assert_eq!(
        validate_dbt_selector(Some("tag:daily,model_a model-b@1"), "select").unwrap(),
        Some("tag:daily,model_a model-b@1".into())
    );
    assert_eq!(validate_dbt_selector(None, "select").unwrap(), None);
    assert_eq!(validate_dbt_selector(Some("   "), "select").unwrap(), None);

    for bad in [
        "--profiles-dir=/etc",
        "-s foo",
        "stg_orders; rm -rf /",
        "stg_orders && cat /etc/passwd",
        "stg_orders\n--vars",
        &"a".repeat(257),
    ] {
        let err = validate_dbt_selector(Some(bad), "select").unwrap_err();
        assert_eq!(
            err.into_api_error().code,
            ErrorCode::ValidationError,
            "expected rejection for selector: {bad:?}"
        );
    }
}

#[test]
fn ephemeral_profiles_yml_uses_env_var_and_escapes_yaml_values() {
    let pg = sample_connector("postgres", "db.internal:5432", 5432, true);
    let pg_yml = render_ephemeral_profiles_yml("jaffle", &pg, "marts_prod", 4).unwrap();
    assert!(pg_yml.contains("env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD')"));
    assert!(!pg_yml.contains("SuperS3cret"));
    let parsed_pg: serde_norway::Value = serde_norway::from_str(&pg_yml).unwrap();
    assert_eq!(
        parsed_pg["jaffle"]["outputs"]["calma"]["type"].as_str(),
        Some("postgres")
    );
    assert_eq!(
        parsed_pg["jaffle"]["outputs"]["calma"]["sslmode"].as_str(),
        Some("require")
    );
    assert_eq!(
        parsed_pg["jaffle"]["outputs"]["calma"]["dbname"].as_str(),
        Some("analytics")
    );

    let ch = sample_connector("clickhouse", "ch.internal", 8443, true);
    let ch_yml = render_ephemeral_profiles_yml("shop", &ch, "analytics", 2).unwrap();
    assert!(ch_yml.contains("env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD')"));
    let parsed_ch: serde_norway::Value = serde_norway::from_str(&ch_yml).unwrap();
    assert_eq!(
        parsed_ch["shop"]["outputs"]["calma"]["type"].as_str(),
        Some("clickhouse")
    );
    assert_eq!(
        parsed_ch["shop"]["outputs"]["calma"]["secure"].as_bool(),
        Some(true)
    );
    assert_eq!(
        parsed_ch["shop"]["outputs"]["calma"]["schema"].as_str(),
        Some("analytics")
    );

    // dbt-clickhouse rejects `database` unless it equals `schema`.
    assert!(parsed_ch["shop"]["outputs"]["calma"]
        .get("database")
        .is_none());
    // Calma discovers only the connector database, so no other target (`FR-9`).
    let err = render_ephemeral_profiles_yml("shop", &ch, "marts", 2).unwrap_err();
    assert!(err.to_string().contains("'analytics'"), "{err}");

    // profiles.yml is Jinja-rendered, where the secret env var is readable.
    let leak = "{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}";
    assert!(render_ephemeral_profiles_yml("shop", &pg, leak, 2).is_err());
    let mut bad_user = pg.clone();
    bad_user.username = Some("{% if 1 %}x{% endif %}".into());
    assert!(render_ephemeral_profiles_yml("shop", &bad_user, "marts", 2).is_err());
}

#[test]
fn packages_yml_policy_blocks_network_by_default_and_offline() {
    let dir = TempDir::new().unwrap();
    // No packages.yml -> no dbt deps needed
    assert!(!check_packages_yml_policy(dir.path(), false, true).unwrap());

    // packages.yml without dbt_packages/ -> rejected when allow_network_packages=false or offline=true
    std::fs::write(dir.path().join("packages.yml"), "packages: []\n").unwrap();
    let err_default = check_packages_yml_policy(dir.path(), false, false).unwrap_err();
    assert_eq!(
        err_default.into_api_error().code,
        ErrorCode::ValidationError
    );

    let err_offline = check_packages_yml_policy(dir.path(), true, true).unwrap_err();
    assert_eq!(
        err_offline.into_api_error().code,
        ErrorCode::ValidationError
    );

    // Allowed when allow_network_packages=true && !offline
    assert!(check_packages_yml_policy(dir.path(), true, false).unwrap());

    // Vendored dbt_packages/ -> allowed even offline & allow_network_packages=false (no dbt deps needed)
    std::fs::create_dir_all(dir.path().join("dbt_packages/dbt_utils")).unwrap();
    assert!(!check_packages_yml_policy(dir.path(), false, true).unwrap());
}

#[test]
fn bounded_log_tail_truncates_over_256kib_utf8_safely_and_redacts_split_secrets() {
    let secret = "SuperS3cretDbtPass!99";
    let mut tail = BoundedLogTail::new(MAX_LOG_TAIL_BYTES);

    // Feed > 400 KiB of multi-byte UTF-8 ("é" is 2 bytes, "🚀" is 4 bytes)
    let chunk = "🚀 log line with é unicode padding 1234567890\n";
    for _ in 0..9_000 {
        tail.push_bytes(chunk.as_bytes());
    }
    // Split secret across two separate push_bytes calls near the tail
    tail.push_bytes(b"error connecting with password=SuperS3cret");
    tail.push_bytes(b"DbtPass!99 failed\n");

    let out = tail.finish(&[secret]);
    assert!(out.starts_with("[...truncated "));
    assert!(!out.contains(secret), "secret leaked into bounded log tail");
    assert!(out.contains("[REDACTED]"));
    // Body after prefix must stay bounded <= MAX_LOG_TAIL_BYTES + small prefix overhead
    assert!(out.len() <= MAX_LOG_TAIL_BYTES + 128);
}

#[test]
fn runtime_probe_and_offline_missing_python_returns_unavailable() {
    let dir = TempDir::new().unwrap();
    let mut cfg = test_app_config(dir.path().to_path_buf());
    cfg.python_bin = Some(PathBuf::from("/nonexistent/calma-missing-python"));
    cfg.dbt_offline = true;

    let status = probe_dbt_runtime(&cfg);
    assert!(!status.available);
    assert_eq!(status.mode, DbtRuntimeMode::Unavailable);
    assert!(status.offline_mode);
    assert!(status.last_error.is_some());

    let err = resolve_or_provision_runtime(&cfg, "postgres").unwrap_err();
    let api_err = err.into_api_error();
    assert_eq!(api_err.status, 503);
    assert_eq!(api_err.code, ErrorCode::DbtRuntimeUnavailable);

    // EC-5: Advisory lock on dbt-venv.lock serializes concurrent holders
    let lock_path = dir.path().join("dbt-venv.lock");
    let guard = acquire_venv_lock(&lock_path).unwrap();
    let lock_path_clone = lock_path.clone();
    let handle = std::thread::spawn(move || {
        let _g2 = acquire_venv_lock(&lock_path_clone).unwrap();
        std::time::Instant::now()
    });
    std::thread::sleep(Duration::from_millis(80));
    let released_at = std::time::Instant::now();
    drop(guard);
    let acquired_at = handle.join().unwrap();
    assert!(
        acquired_at >= released_at,
        "second holder should not acquire lock before first releases"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn subprocess_runner_env_clear_timeout_process_group_kill_and_cancel() {
    let dir = TempDir::new().unwrap();
    let run_dir = dir.path().join("run1");
    std::fs::create_dir_all(&run_dir).unwrap();

    // 1. Verify env_clear strips CALMA_MASTER_KEY & CALMA_BOOTSTRAP_TOKEN while passing DBT_ENV_SECRET_CALMA_TARGET_PASSWORD
    std::env::set_var("CALMA_MASTER_KEY", "test-master-key-must-not-leak");
    std::env::set_var("CALMA_BOOTSTRAP_TOKEN", "test-bootstrap-must-not-leak");
    let (_tx, rx) = watch::channel(CancelReason::None);
    let res = run_dbt_subprocess(
        SubprocessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                "echo MK=${CALMA_MASTER_KEY:-ABSENT} BT=${CALMA_BOOTSTRAP_TOKEN:-ABSENT} PW=${DBT_ENV_SECRET_CALMA_TARGET_PASSWORD:-ABSENT}".into(),
            ],
            cwd: run_dir.clone(),
            home_dir: run_dir.clone(),
            venv_dir: None,
            target_password: "SuperS3cretDbtPass!99".into(),
            timeout: Duration::from_secs(10),
            grace_period: Duration::from_secs(1),
        },
        rx,
    )
    .await
    .unwrap();
    assert_eq!(res.outcome, SubprocessOutcome::Exited { code: 0 });
    assert!(res.log_tail.contains("MK=ABSENT"));
    assert!(res.log_tail.contains("BT=ABSENT"));
    assert!(res.log_tail.contains("PW=[REDACTED]"));
    assert!(!res.log_tail.contains("SuperS3cretDbtPass!99"));

    // 2. Timeout kills entire process group including grandchild sleep
    let pid_file = run_dir.join("grandchild.pid");
    let (_tx2, rx2) = watch::channel(CancelReason::None);
    let res_to = run_dbt_subprocess(
        SubprocessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                format!("sleep 60 & echo $! > {} ; wait", pid_file.display()),
            ],
            cwd: run_dir.clone(),
            home_dir: run_dir.clone(),
            venv_dir: None,
            target_password: String::new(),
            timeout: Duration::from_millis(400),
            grace_period: Duration::from_millis(200),
        },
        rx2,
    )
    .await
    .unwrap();
    assert_eq!(res_to.outcome, SubprocessOutcome::TimedOut);
    if let Ok(pid_str) = std::fs::read_to_string(&pid_file) {
        if let Ok(gpid) = pid_str.trim().parse::<i32>() {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let alive = unsafe { libc::kill(gpid, 0) } == 0;
            assert!(!alive, "grandchild pid {gpid} survived process-group kill");
        }
    }

    // 3. Cancel & ServerShutdown signals
    let (tx3, rx3) = watch::channel(CancelReason::None);
    let run_dir3 = run_dir.clone();
    let cancel_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = tx3.send(CancelReason::UserCancelled);
    });
    let res_cancel = run_dbt_subprocess(
        SubprocessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: run_dir3.clone(),
            home_dir: run_dir3,
            venv_dir: None,
            target_password: String::new(),
            timeout: Duration::from_secs(10),
            grace_period: Duration::from_millis(200),
        },
        rx3,
    )
    .await
    .unwrap();
    cancel_task.await.unwrap();
    assert_eq!(res_cancel.outcome, SubprocessOutcome::Cancelled);

    let (tx4, rx4) = watch::channel(CancelReason::None);
    let run_dir4 = run_dir.clone();
    let sd_task = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(150)).await;
        let _ = tx4.send(CancelReason::ServerShutdown);
    });
    let res_sd = run_dbt_subprocess(
        SubprocessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), "sleep 30".into()],
            cwd: run_dir4.clone(),
            home_dir: run_dir4,
            venv_dir: None,
            target_password: String::new(),
            timeout: Duration::from_secs(10),
            grace_period: Duration::from_millis(200),
        },
        rx4,
    )
    .await
    .unwrap();
    sd_task.await.unwrap();
    assert_eq!(res_sd.outcome, SubprocessOutcome::ServerShutdown);
}

#[tokio::test]
async fn dbt_worker_enforces_host_allowlist_toctou_local_path_and_reaps_stale_runs() {
    use std::sync::Arc;

    use calma_core::{HostAllowlist, SecretCipher};
    use calma_dbt::{DbtWorker, DbtWorkerConfig};
    use calma_store::{
        ConnectorRepo, DbtCommand, DbtProjectRecord, DbtRepo, DbtRunStatus, DbtSourceMode,
        NewDbtRun, SqliteStore, User, UserRepo, UserRole,
    };

    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap(),
    );
    let now = "2026-12-22T00:00:00.000Z";
    store
        .create_user(&User {
            id: "u1".into(),
            email: "admin@example.com".into(),
            name: "Admin".into(),
            password_hash: "hash".into(),
            role: UserRole::Admin,
            disabled: false,
            created_at: now.into(),
            updated_at: now.into(),
        })
        .await
        .unwrap();

    // Connector pointing to 10.99.99.99 (disallowed by allowlist 127.0.0.1/32)
    store
        .create_connector(&sample_connector("postgres", "10.99.99.99", 5432, false))
        .await
        .unwrap();

    let projects_root = dir.path().join("dbt_root");
    let local_proj = projects_root.join("my_proj");
    std::fs::create_dir_all(local_proj.join("models")).unwrap();
    std::fs::write(
        local_proj.join("dbt_project.yml"),
        "name: 'my_proj'\nprofile: 'my_proj'\n",
    )
    .unwrap();
    std::fs::write(local_proj.join("models/m1.sql"), "select 1 as id\n").unwrap();

    store
        .create_dbt_project(&DbtProjectRecord {
            id: "p1".into(),
            name: "Local Proj".into(),
            source_mode: DbtSourceMode::LocalPath,
            local_path: Some(local_proj.display().to_string()),
            bundle_hash: None,
            dbt_project_name: Some("my_proj".into()),
            target_connector_id: "c1".into(),
            target_schema: "public".into(),
            threads: 2,
            timeout_secs: 60,
            allow_network_packages: false,
            last_manifest_hash: None,
            last_manifest_at: None,
            description: String::new(),
            owner_id: "u1".into(),
            created_by: "u1".into(),
            created_at: now.into(),
            updated_at: now.into(),
        })
        .await
        .unwrap();

    let mut cfg = test_app_config(dir.path().to_path_buf());
    cfg.dbt_projects_root = Some(projects_root.clone());
    cfg.host_allowlist = Some(HostAllowlist::parse("127.0.0.1/32").unwrap());
    let cipher = Arc::new(SecretCipher::from_key_bytes(cfg.master_key));
    let worker = DbtWorker::new(
        Arc::clone(&store),
        cfg.clone(),
        Arc::clone(&cipher),
        DbtWorkerConfig {
            worker_id: "test-w1".into(),
            poll_interval: Duration::from_millis(20),
            heartbeat_interval: Duration::from_secs(10),
            stale_threshold: Duration::from_secs(30),
        },
    );

    // 1. EC-9: Disallowed host rejected pre-spawn
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r-host".into(),
            project_id: "p1".into(),
            command: DbtCommand::Parse,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "u1".into(),
            created_at: now.into(),
        })
        .await
        .unwrap();
    let (_sd_tx, sd_rx) = watch::channel(false);
    assert!(worker.run_once(&sd_rx).await.unwrap());
    let (r_host, _) = store.get_dbt_run("r-host").await.unwrap().unwrap();
    assert_eq!(r_host.status, DbtRunStatus::Failed);
    assert!(
        r_host
            .error_summary
            .as_deref()
            .unwrap_or("")
            .contains("ALLOWLIST")
            || r_host
                .error_summary
                .as_deref()
                .unwrap_or("")
                .to_ascii_lowercase()
                .contains("allowlist")
    );

    // 2. Review Focus #2 (TOCTOU): Add .py model after registration -> rejected before spawn
    std::fs::write(local_proj.join("models/evil.py"), "def model(): pass\n").unwrap();
    let mut cfg_open = cfg.clone();
    cfg_open.host_allowlist = None;
    let worker2 = DbtWorker::new(
        Arc::clone(&store),
        cfg_open,
        Arc::clone(&cipher),
        DbtWorkerConfig::default(),
    );
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r-toctou".into(),
            project_id: "p1".into(),
            command: DbtCommand::Parse,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "u1".into(),
            created_at: now.into(),
        })
        .await
        .unwrap();
    assert!(worker2.run_once(&sd_rx).await.unwrap());
    let (r_toctou, _) = store.get_dbt_run("r-toctou").await.unwrap().unwrap();
    assert_eq!(r_toctou.status, DbtRunStatus::Failed);
    assert!(r_toctou
        .error_summary
        .as_deref()
        .unwrap_or("")
        .contains("Python"));

    // Spec 03 EC-4: a scheduled run has no check before it is added, so the
    // worker records the code of a missing runtime.
    std::fs::remove_file(local_proj.join("models/evil.py")).unwrap();
    let mut cfg_no_python = cfg.clone();
    cfg_no_python.host_allowlist = None;
    cfg_no_python.python_bin = Some(PathBuf::from("/nonexistent/calma-missing-python"));
    let worker3 = DbtWorker::new(
        Arc::clone(&store),
        cfg_no_python,
        Arc::clone(&cipher),
        DbtWorkerConfig::default(),
    );
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r-runtime".into(),
            project_id: "p1".into(),
            command: DbtCommand::Build,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "u1".into(),
            created_at: now.into(),
        })
        .await
        .unwrap();
    assert!(worker3.run_once(&sd_rx).await.unwrap());
    let (r_runtime, _) = store.get_dbt_run("r-runtime").await.unwrap().unwrap();
    assert_eq!(r_runtime.status, DbtRunStatus::Failed);
    let summary = r_runtime.error_summary.unwrap_or_default();
    assert!(
        summary.starts_with("DBT_RUNTIME_UNAVAILABLE: "),
        "{summary}"
    );

    // 3. AC-7: Reap stale running run as WORKER_LOST
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r-stale".into(),
            project_id: "p1".into(),
            command: DbtCommand::Run,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "u1".into(),
            created_at: "2020-01-01T00:00:00.000Z".into(),
        })
        .await
        .unwrap();
    store
        .claim_next_dbt_run("dead-worker", "2020-01-01T00:00:00.000Z")
        .await
        .unwrap()
        .unwrap();
    let reaped = worker2.reap_stale_once().await;
    assert_eq!(reaped, vec!["r-stale".to_string()]);
    let (r_stale, _) = store.get_dbt_run("r-stale").await.unwrap().unwrap();
    assert_eq!(r_stale.status, DbtRunStatus::Failed);
    assert_eq!(r_stale.error_summary.as_deref(), Some("WORKER_LOST"));
}

#[cfg(unix)]
#[tokio::test]
async fn m2_review_fixes_dropped_cancel_tx_does_not_deadlock_and_pg_defaults_match() {
    use calma_connector::merge_discovered_tables;
    use calma_store::DiscoveredTable;

    // 1. Critical #2: Dropping cancel_tx before subprocess finishes must NOT deadlock.
    let dir = TempDir::new().unwrap();
    let (tx, rx) = watch::channel(CancelReason::None);
    drop(tx);
    let res = tokio::time::timeout(
        Duration::from_secs(3),
        run_dbt_subprocess(
            SubprocessSpec {
                program: PathBuf::from("/bin/sh"),
                args: vec!["-c".into(), "echo done".into()],
                cwd: dir.path().to_path_buf(),
                home_dir: dir.path().to_path_buf(),
                venv_dir: None,
                target_password: String::new(),
                timeout: Duration::from_secs(5),
                grace_period: Duration::from_millis(200),
            },
            rx,
        ),
    )
    .await
    .expect("run_dbt_subprocess deadlocked when cancel_tx was dropped")
    .unwrap();
    assert_eq!(res.outcome, SubprocessOutcome::Exited { code: 0 });
    assert!(res.log_tail.contains("done"));

    // 2. Important #11: Postgres connector with database_name=None defaults to "postgres" (not "default"),
    // and empty username is rejected for Postgres.
    let mut pg_no_db = sample_connector("postgres", "127.0.0.1", 5432, false);
    pg_no_db.database_name = None;
    let pg_yml = render_ephemeral_profiles_yml("shop", &pg_no_db, "public", 2).unwrap();
    let parsed_pg: serde_norway::Value = serde_norway::from_str(&pg_yml).unwrap();
    assert_eq!(
        parsed_pg["shop"]["outputs"]["calma"]["dbname"].as_str(),
        Some("postgres")
    );
    let mut pg_no_user = sample_connector("postgres", "127.0.0.1", 5432, false);
    pg_no_user.username = None;
    assert!(render_ephemeral_profiles_yml("shop", &pg_no_user, "public", 2).is_err());

    // 3. Critical #1: merge_discovered_tables preserves existing table id & is_queryable=false ACL.
    let existing = vec![DiscoveredTable {
        id: "stable-tbl-id".into(),
        connector_id: "c1".into(),
        schema_name: "public".into(),
        name: "secret_payroll".into(),
        table_type: "BASE TABLE".into(),
        row_count: Some(10),
        file_path: None,
        columns: vec![],
        is_queryable: false,
        updated_at: "2026-12-22T00:00:00Z".into(),
    }];
    let incoming = vec![
        DiscoveredTable {
            id: "new-id-ignored".into(),
            connector_id: "c1".into(),
            schema_name: "public".into(),
            name: "secret_payroll".into(),
            table_type: "BASE TABLE".into(),
            row_count: Some(12),
            file_path: None,
            columns: vec![],
            is_queryable: true,
            updated_at: "2026-12-22T01:00:00Z".into(),
        },
        DiscoveredTable {
            id: "new-fct-id".into(),
            connector_id: "c1".into(),
            schema_name: "public".into(),
            name: "fct_orders".into(),
            table_type: "BASE TABLE".into(),
            row_count: Some(50),
            file_path: None,
            columns: vec![],
            is_queryable: true,
            updated_at: "2026-12-22T01:00:00Z".into(),
        },
    ];
    let merged = merge_discovered_tables("c1", &existing, incoming, "2026-12-22T01:00:00Z");
    let payroll = merged.iter().find(|t| t.name == "secret_payroll").unwrap();
    assert_eq!(payroll.id, "stable-tbl-id");
    assert!(!payroll.is_queryable);
    let fct = merged.iter().find(|t| t.name == "fct_orders").unwrap();
    assert!(fct.is_queryable);
}

#[cfg(unix)]
#[tokio::test]
async fn cancel_kills_grandchild_that_ignores_sigterm() {
    let dir = TempDir::new().unwrap();
    let pid_file = dir.path().join("grandchild.pid");
    let script = format!(
        "sh -c 'trap \"\" TERM; exec sleep 60' >/dev/null 2>&1 & echo $! > '{}'; wait",
        pid_file.display()
    );
    let (tx, rx) = watch::channel(CancelReason::None);
    let cancel = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(400)).await;
        let _ = tx.send(CancelReason::UserCancelled);
    });
    run_dbt_subprocess(
        SubprocessSpec {
            program: PathBuf::from("/bin/sh"),
            args: vec!["-c".into(), script],
            cwd: dir.path().to_path_buf(),
            home_dir: dir.path().to_path_buf(),
            venv_dir: None,
            target_password: String::new(),
            timeout: Duration::from_secs(10),
            grace_period: Duration::from_millis(300),
        },
        rx,
    )
    .await
    .unwrap();
    cancel.await.unwrap();
    let pid: i32 = std::fs::read_to_string(&pid_file)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let alive = unsafe { libc::kill(pid, 0) } == 0;
    if alive {
        unsafe { libc::kill(pid, libc::SIGKILL) };
    }
    assert!(!alive, "grandchild {pid} survived cancel");
}

/// A fake interpreter stands in for dbt: it renders the password into a compiled
/// manifest the way `adapter.config.credentials.password` would.
#[cfg(unix)]
#[tokio::test]
async fn worker_redacts_manifest_and_removes_run_dir() {
    use std::os::unix::fs::PermissionsExt;
    use std::sync::Arc;

    use calma_core::SecretCipher;
    use calma_dbt::{DbtWorker, DbtWorkerConfig};
    use calma_store::{
        ConnectorRepo, DbtCommand, DbtProjectRecord, DbtRepo, DbtRunStatus, DbtSourceMode,
        NewDbtRun, SqliteStore, User, UserRepo, UserRole,
    };

    let dir = TempDir::new().unwrap();
    let store = Arc::new(
        SqliteStore::connect(&dir.path().join("calma.db"))
            .await
            .unwrap(),
    );
    let now = "2026-12-23T00:00:00.000Z";
    store
        .create_user(&User {
            id: "u1".into(),
            email: "admin@example.com".into(),
            name: "Admin".into(),
            password_hash: "hash".into(),
            role: UserRole::Admin,
            disabled: false,
            created_at: now.into(),
            updated_at: now.into(),
        })
        .await
        .unwrap();

    let fake_python = dir.path().join("fake-python");
    std::fs::write(
        &fake_python,
        r#"#!/bin/sh
if [ "$1" = "-c" ]; then
  echo '{"python_version":"3.12.0","dbt_core_version":"1.11.6","adapters":["postgres"]}'
  exit 0
fi
case "$*" in
  *" deps "*) printf '%s' "$DBT_ENV_SECRET_CALMA_TARGET_PASSWORD" > deps_password; exit 0 ;;
esac
while [ $# -gt 0 ]; do [ "$1" = "--target-path" ] && target="$2"; shift; done
cat > "$target/manifest.json" <<JSON
{"metadata":{"dbt_schema_version":"https://schemas.getdbt.com/dbt/manifest/v12.json"},
"sources":{},"nodes":{"model.p.m":{"unique_id":"model.p.m","resource_type":"model",
"package_name":"p","name":"m","schema":"public","alias":"m",
"compiled_code":"select '$DBT_ENV_SECRET_CALMA_TARGET_PASSWORD' as pw"}}}
JSON
"#,
    )
    .unwrap();
    std::fs::set_permissions(&fake_python, std::fs::Permissions::from_mode(0o755)).unwrap();

    let mut cfg = test_app_config(dir.path().to_path_buf());
    cfg.python_bin = Some(fake_python);
    cfg.dbt_projects_root = Some(dir.path().join("root"));
    let proj = dir.path().join("root/p");
    std::fs::create_dir_all(&proj).unwrap();
    std::fs::write(proj.join("dbt_project.yml"), "name: 'p'\nprofile: 'p'\n").unwrap();

    std::fs::write(proj.join("packages.yml"), "packages: []\n").unwrap();

    let cipher = Arc::new(SecretCipher::from_key_bytes(cfg.master_key));
    let secret = cipher.encrypt("c1", "LeakMe-9f3a!").unwrap();
    // A warehouse that never answers: catalog discovery blocks until we drop it.
    let warehouse = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = i64::from(warehouse.local_addr().unwrap().port());
    let mut conn = sample_connector("postgres", "127.0.0.1", port, false);
    conn.password_ciphertext = Some(secret.ciphertext);
    conn.password_nonce = Some(secret.nonce.to_vec());
    conn.key_id = Some(secret.key_id);
    store.create_connector(&conn).await.unwrap();
    store
        .create_dbt_project(&DbtProjectRecord {
            id: "p1".into(),
            name: "P".into(),
            source_mode: DbtSourceMode::LocalPath,
            local_path: Some(proj.display().to_string()),
            bundle_hash: None,
            dbt_project_name: Some("p".into()),
            target_connector_id: "c1".into(),
            target_schema: "public".into(),
            threads: 1,
            timeout_secs: 60,
            allow_network_packages: true,
            last_manifest_hash: None,
            last_manifest_at: None,
            description: String::new(),
            owner_id: "u1".into(),
            created_by: "u1".into(),
            created_at: now.into(),
            updated_at: now.into(),
        })
        .await
        .unwrap();
    store
        .enqueue_dbt_run(&NewDbtRun {
            id: "r1".into(),
            project_id: "p1".into(),
            command: DbtCommand::Run,
            select_expr: None,
            exclude_expr: None,
            full_refresh: false,
            timeout_secs: 60,
            triggered_by: "u1".into(),
            created_at: now.into(),
        })
        .await
        .unwrap();

    let worker = DbtWorker::new(Arc::clone(&store), cfg, cipher, DbtWorkerConfig::default());
    let (_sd_tx, sd_rx) = watch::channel(false);
    let handle = tokio::spawn(async move { worker.run_once(&sd_rx).await.unwrap() });
    let socket = tokio::time::timeout(Duration::from_secs(30), warehouse.accept())
        .await
        .expect("catalog discovery must connect")
        .unwrap();
    // A client that sees "success" must already find the refreshed tables (`FR-9`).
    let (during, _) = store.get_dbt_run("r1").await.unwrap().unwrap();
    assert_eq!(during.status, DbtRunStatus::Running);
    drop((socket, warehouse));
    assert!(handle.await.unwrap());

    let (run, _) = store.get_dbt_run("r1").await.unwrap().unwrap();
    assert_eq!(run.status, DbtRunStatus::Success, "{:?}", run.error_summary);
    let nodes = store.list_dbt_nodes("p1").await.unwrap();
    assert_eq!(
        nodes[0].0.compiled_sql.as_deref(),
        Some("select '[REDACTED]' as pw")
    );
    assert!(!dir.path().join("dbt/runs/r1").exists());
    // `dbt deps` ran, and without the target password.
    assert_eq!(
        std::fs::read_to_string(proj.join("deps_password")).unwrap(),
        ""
    );
}
