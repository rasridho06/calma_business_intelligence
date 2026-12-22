//! `calma bench seed` / `calma bench run` subcommands (`NFR-2`, `NFR-10`).
//!
//! Seeds a realistic interconnected BI workspace and immutable commit history
//! into SQLite WAL, then drives the real `build_api_router` in-process to
//! measure `p50`/`p95`/`p99`/`max` latency for the five control-plane endpoints.

use std::collections::HashMap;
use std::time::Instant;

use axum::body::Body;
use calma_api::state::{LOGIN_RATE_WINDOW_SECS, MAX_LOGIN_FAILURES};
use calma_api::{build_api_router, AppState};
use calma_auth::{generate_session_token, hash_password, LoginRateLimiter, SESSION_COOKIE_NAME};
use calma_bi::{
    canonicalize_asset, AssetPayload, ChartDef, ChartType, DashboardDef, DashboardFilterDef,
    DashboardLayoutItem, DatasetDef, FilterOperator, MetricDef, TimeGrain,
};
use calma_core::{AppConfig, SecretCipher};
use calma_store::{
    AssetKind, ChangeAction, ConnectorRecord, ConnectorRepo, NewWorkspaceCommit,
    PreparedAssetChange, Session, SessionRepo, SqliteStore, User, UserRepo, UserRole,
    WorkspaceRepo,
};
use chrono::{DateTime, Duration, SecondsFormat, Utc};
use http::{header, Request, StatusCode};
use serde::Serialize;
use serde_json::{json, Value};
use tower::ServiceExt;
use uuid::Uuid;

use crate::cli::{BenchCommand, BenchRunArgs, BenchSeedArgs};
use crate::server::DB_FILE_NAME;

const MAIN_BRANCH: &str = "main";
const BENCH_ADMIN_EMAIL: &str = "bench@calma.local";
const BENCH_CONNECTOR_ID: &str = "bench-connector";
const HOT_DASHBOARD_ID: &str = "dash-000";
const WARMUP_ITERATIONS: usize = 2;

#[derive(Debug, Clone)]
struct AssetCounts {
    datasets: usize,
    metrics: usize,
    charts: usize,
    dashboards: usize,
}

impl AssetCounts {
    fn from_total(total: usize) -> Result<Self, String> {
        if total < 4 {
            return Err("--assets must be at least 4".to_string());
        }
        let datasets = (total / 5).max(1);
        let metrics = ((total * 3) / 10).max(1);
        let charts = ((total * 3) / 10).max(1);
        let assigned = datasets + metrics + charts;
        let dashboards = if total > assigned {
            total - assigned
        } else {
            return Err("--assets must be at least 4".to_string());
        };
        Ok(Self {
            datasets,
            metrics,
            charts,
            dashboards,
        })
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SeedSummary {
    assets: usize,
    datasets: usize,
    metrics: usize,
    charts: usize,
    dashboards: usize,
    commits: usize,
    published_dashboards: usize,
    early_commit_id: String,
    head_commit_id: String,
    hot_dashboard_id: String,
    elapsed_ms: f64,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct EndpointMetrics {
    name: String,
    path: String,
    status: u16,
    p50_ms: f64,
    p95_ms: f64,
    p99_ms: f64,
    max_ms: f64,
    pass: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BenchReport {
    assets: usize,
    commits: usize,
    iterations: usize,
    max_p95_ms: f64,
    early_commit_id: String,
    head_commit_id: String,
    hot_dashboard_id: String,
    endpoints: Vec<EndpointMetrics>,
    pass: bool,
}

/// Dispatch `calma bench <seed|run>`.
pub async fn dispatch(command: BenchCommand) -> Result<(), String> {
    match command {
        BenchCommand::Seed(args) => seed(&args).await,
        BenchCommand::Run(args) => run(&args).await,
    }
}

fn fmt_ts(ts: DateTime<Utc>) -> String {
    ts.to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn make_change(
    asset_type: AssetKind,
    asset_id: String,
    action: ChangeAction,
    base_blob_hash: Option<String>,
    raw_payload: &Value,
) -> Result<(PreparedAssetChange, String, AssetPayload), String> {
    let (asset, blob) = canonicalize_asset(asset_type, raw_payload)
        .map_err(|err| format!("failed to canonicalize {asset_type:?} '{asset_id}': {err}"))?;
    let next_hash = blob.hash.clone();
    let change = PreparedAssetChange {
        asset_type,
        asset_id,
        action,
        base_blob_hash,
        head_name: Some(asset.head_name().to_string()),
        connector_id: asset.connector_id().map(str::to_string),
        after_blob: Some(blob),
    };
    Ok((change, next_hash, asset))
}

fn payload_to_value(payload: &AssetPayload) -> Result<Value, String> {
    match payload {
        AssetPayload::Dataset(d) => serde_json::to_value(d),
        AssetPayload::Metric(m) => serde_json::to_value(m),
        AssetPayload::Chart(c) => serde_json::to_value(c),
        AssetPayload::Dashboard(d) => serde_json::to_value(d),
    }
    .map_err(|err| format!("failed to serialize asset payload: {err}"))
}

async fn ensure_bench_admin(store: &SqliteStore, now: &str) -> Result<User, String> {
    if let Some(existing) = store
        .get_user_by_email(BENCH_ADMIN_EMAIL)
        .await
        .map_err(|err| format!("failed to look up benchmark admin: {err}"))?
    {
        return Ok(existing);
    }
    // Generate a throwaway CSPRNG password (`FR-5`): `bench run` authenticates
    // via a temporary session row and never needs a known credential.
    let ephemeral_password = generate_session_token();
    let password_hash = hash_password(&ephemeral_password.raw_cookie_value)
        .map_err(|err| format!("failed to hash benchmark password: {err}"))?;
    let user = User {
        id: Uuid::new_v4().to_string(),
        email: BENCH_ADMIN_EMAIL.to_string(),
        name: "Benchmark Admin".to_string(),
        password_hash,
        role: UserRole::Admin,
        disabled: false,
        created_at: now.to_string(),
        updated_at: now.to_string(),
    };
    store
        .create_user(&user)
        .await
        .map_err(|err| format!("failed to create benchmark admin: {err}"))?;
    Ok(user)
}

async fn ensure_bench_connector(
    store: &SqliteStore,
    owner_id: &str,
    now: &str,
) -> Result<(), String> {
    if store
        .get_connector(BENCH_CONNECTOR_ID)
        .await
        .map_err(|err| format!("failed to look up benchmark connector: {err}"))?
        .is_some()
    {
        return Ok(());
    }
    let connector = ConnectorRecord {
        id: BENCH_CONNECTOR_ID.to_string(),
        name: "Benchmark Local Connector".to_string(),
        connector_type: "local_file".to_string(),
        host: None,
        port: None,
        database_name: None,
        schema_name: None,
        username: None,
        password_ciphertext: None,
        password_nonce: None,
        key_id: None,
        tls: false,
        status: "connected".to_string(),
        last_error: None,
        last_tested_at: Some(now.to_string()),
        created_by: owner_id.to_string(),
        created_at: now.to_string(),
        updated_at: now.to_string(),
    };
    store
        .create_connector(&connector)
        .await
        .map_err(|err| format!("failed to create benchmark connector: {err}"))?;
    Ok(())
}

/// Seed `args.assets` interconnected BI assets and `args.commits` commits.
pub async fn seed(args: &BenchSeedArgs) -> Result<(), String> {
    if args.commits < 1 {
        return Err("--commits must be at least 1".to_string());
    }
    let counts = AssetCounts::from_total(args.assets)?;
    let started = Instant::now();

    let config = AppConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let db_path = config.data_dir.join(DB_FILE_NAME);
    let store = SqliteStore::connect(&db_path)
        .await
        .map_err(|err| format!("failed to open '{}': {err}", db_path.display()))?;

    if store
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(|err| format!("failed to read branch HEAD: {err}"))?
        .is_some()
    {
        store.close().await;
        return Err(
            "workspace branch 'main' already has commits; run `calma bench seed` against a fresh CALMA_DATA_DIR"
                .to_string(),
        );
    }

    let base_time = Utc::now() - Duration::seconds(args.commits as i64 + 10);
    let init_ts = fmt_ts(base_time);
    let admin = ensure_bench_admin(&store, &init_ts).await?;
    ensure_bench_connector(&store, &admin.id, &init_ts).await?;

    // Track current blob hashes and payloads in memory for fast incremental seeding.
    let mut state_map: HashMap<(AssetKind, String), (String, AssetPayload)> =
        HashMap::with_capacity(args.assets);
    let mut initial_changes = Vec::with_capacity(args.assets);

    for i in 0..counts.datasets {
        let id = format!("ds-{i:03}");
        let raw = serde_json::to_value(DatasetDef {
            name: format!("Dataset {i:03}"),
            description: Some(format!("Benchmark dataset {i:03}")),
            connector_id: BENCH_CONNECTOR_ID.to_string(),
            sql: format!("SELECT id, region, amount, created_at FROM orders_{i:03}"),
            contract: None,
        })
        .map_err(|err| err.to_string())?;
        let (change, hash, payload) = make_change(
            AssetKind::Dataset,
            id.clone(),
            ChangeAction::Create,
            None,
            &raw,
        )?;
        state_map.insert((AssetKind::Dataset, id), (hash, payload));
        initial_changes.push(change);
    }

    for i in 0..counts.metrics {
        let id = format!("m-{i:03}");
        let ds_idx = i % counts.datasets;
        let raw = serde_json::to_value(MetricDef {
            name: format!("Metric {i:03}"),
            description: Some(format!("Benchmark metric {i:03}")),
            dataset_id: format!("ds-{ds_idx:03}"),
            expression: "SUM(amount)".to_string(),
            default_time_grain: Some(TimeGrain::Day),
            filter_sql: None,
        })
        .map_err(|err| err.to_string())?;
        let (change, hash, payload) = make_change(
            AssetKind::Metric,
            id.clone(),
            ChangeAction::Create,
            None,
            &raw,
        )?;
        state_map.insert((AssetKind::Metric, id), (hash, payload));
        initial_changes.push(change);
    }

    for i in 0..counts.charts {
        let id = format!("ch-{i:03}");
        let m_idx = i % counts.metrics;
        let ds_idx = m_idx % counts.datasets;
        let raw = serde_json::to_value(ChartDef {
            name: format!("Chart {i:03}"),
            description: Some(format!("Benchmark chart {i:03}")),
            dataset_id: format!("ds-{ds_idx:03}"),
            chart_type: if i % 2 == 0 {
                ChartType::Bar
            } else {
                ChartType::Line
            },
            metric_ids: vec![format!("m-{m_idx:03}")],
            dimension_columns: vec!["region".to_string()],
            time_column: Some("created_at".to_string()),
            time_grain: Some(TimeGrain::Day),
            limit: Some(500),
            sort: None,
            echarts_options: None,
        })
        .map_err(|err| err.to_string())?;
        let (change, hash, payload) = make_change(
            AssetKind::Chart,
            id.clone(),
            ChangeAction::Create,
            None,
            &raw,
        )?;
        state_map.insert((AssetKind::Chart, id), (hash, payload));
        initial_changes.push(change);
    }

    let widgets_per_dash = counts.charts.min(3);
    for i in 0..counts.dashboards {
        let id = format!("dash-{i:03}");
        let mut layout = Vec::with_capacity(widgets_per_dash);
        for w in 0..widgets_per_dash {
            let ch_idx = (i + w) % counts.charts;
            layout.push(DashboardLayoutItem {
                chart_id: format!("ch-{ch_idx:03}"),
                x: (w as i32) * 4,
                y: 0,
                w: 4,
                h: 4,
            });
        }
        let raw = serde_json::to_value(DashboardDef {
            title: format!("Dashboard {i:03}"),
            description: Some(format!("Initial benchmark description for {id}")),
            layout,
            filters: vec![
                DashboardFilterDef {
                    id: "f-region".to_string(),
                    column: "region".to_string(),
                    operator: FilterOperator::Eq,
                    default_value: Some(json!("TH")),
                },
                DashboardFilterDef {
                    id: "f-date".to_string(),
                    column: "created_at".to_string(),
                    operator: FilterOperator::Gte,
                    default_value: None,
                },
            ],
        })
        .map_err(|err| err.to_string())?;
        let (change, hash, payload) = make_change(
            AssetKind::Dashboard,
            id.clone(),
            ChangeAction::Create,
            None,
            &raw,
        )?;
        state_map.insert((AssetKind::Dashboard, id), (hash, payload));
        initial_changes.push(change);
    }

    let early_commit_id = Uuid::new_v4().to_string();
    store
        .append_workspace_commit(&NewWorkspaceCommit {
            id: early_commit_id.clone(),
            branch: MAIN_BRANCH.to_string(),
            expected_parent_commit_id: None,
            author_id: admin.id.clone(),
            message: format!("seed initial {} BI assets", args.assets),
            created_at: fmt_ts(base_time + Duration::seconds(1)),
            changes: initial_changes,
        })
        .await
        .map_err(|err| format!("failed to append initial commit: {err}"))?;

    let mut head_commit_id = early_commit_id.clone();

    for seq in 2..=args.commits {
        let step = seq - 2;
        let (asset_kind, asset_id) = match step % 3 {
            0 => {
                // Keep `dash-000` hot (updated ~every 6th dashboard step) so blame
                // traverses a deep history while leaving `description` & `f-region`
                // anchored at commit 1.
                let dash_idx = if (step / 3) % 6 == 0 {
                    0
                } else {
                    (step / 3) % counts.dashboards
                };
                (AssetKind::Dashboard, format!("dash-{dash_idx:03}"))
            }
            1 => (
                AssetKind::Chart,
                format!("ch-{:03}", (step / 3) % counts.charts),
            ),
            _ => (
                AssetKind::Metric,
                format!("m-{:03}", (step / 3) % counts.metrics),
            ),
        };

        let key = (asset_kind, asset_id.clone());
        let (base_hash, mut payload) = state_map
            .get(&key)
            .cloned()
            .ok_or_else(|| format!("missing seeded asset {asset_kind:?}:{asset_id}"))?;

        match &mut payload {
            AssetPayload::Dashboard(d) => {
                d.title = format!("{} (rev {seq})", asset_id);
                if let Some(first) = d.layout.first_mut() {
                    first.w = 4 + ((seq % 4) as i32);
                }
            }
            AssetPayload::Chart(c) => {
                c.name = format!("{} (rev {seq})", asset_id);
                c.limit = Some(250 + ((seq as u64 % 5) * 50));
            }
            AssetPayload::Metric(m) => {
                m.name = format!("{} (rev {seq})", asset_id);
                m.description = Some(format!("Updated at commit {seq}"));
            }
            AssetPayload::Dataset(_) => {}
        }

        let raw = payload_to_value(&payload)?;
        let (change, next_hash, normalized) = make_change(
            asset_kind,
            asset_id,
            ChangeAction::Update,
            Some(base_hash),
            &raw,
        )?;
        let commit_id = Uuid::new_v4().to_string();
        store
            .append_workspace_commit(&NewWorkspaceCommit {
                id: commit_id.clone(),
                branch: MAIN_BRANCH.to_string(),
                expected_parent_commit_id: Some(head_commit_id),
                author_id: admin.id.clone(),
                message: format!("commit {seq}: update {}", change.asset_id),
                created_at: fmt_ts(base_time + Duration::seconds(seq as i64)),
                changes: vec![change],
            })
            .await
            .map_err(|err| format!("failed to append commit {seq}: {err}"))?;
        state_map.insert(key, (next_hash, normalized));
        head_commit_id = commit_id;
    }

    let publish_count = (counts.dashboards / 2).max(1);
    let publish_ts = fmt_ts(base_time + Duration::seconds(args.commits as i64 + 1));
    for i in 0..publish_count {
        let id = format!("dash-{i:03}");
        store
            .set_dashboard_published_commit(&id, Some(&head_commit_id), &publish_ts)
            .await
            .map_err(|err| format!("failed to publish dashboard '{id}': {err}"))?;
    }

    store.close().await;

    let summary = SeedSummary {
        assets: args.assets,
        datasets: counts.datasets,
        metrics: counts.metrics,
        charts: counts.charts,
        dashboards: counts.dashboards,
        commits: args.commits,
        published_dashboards: publish_count,
        early_commit_id,
        head_commit_id,
        hot_dashboard_id: HOT_DASHBOARD_ID.to_string(),
        elapsed_ms: started.elapsed().as_secs_f64() * 1000.0,
    };
    let line = serde_json::to_string_pretty(&summary).map_err(|err| err.to_string())?;
    println!("{line}");
    Ok(())
}

async fn find_commit_span(store: &SqliteStore) -> Result<(String, String, usize), String> {
    let head = store
        .get_branch_head(MAIN_BRANCH)
        .await
        .map_err(|err| format!("failed to read branch HEAD: {err}"))?
        .ok_or_else(|| "no commits found; run `calma bench seed` first".to_string())?;

    let mut total = 0usize;
    let mut cursor: Option<String> = None;
    let mut earliest = head.clone();

    loop {
        let page = store
            .list_workspace_commits(MAIN_BRANCH, 200, cursor.as_deref())
            .await
            .map_err(|err| format!("failed to walk commits: {err}"))?;
        if page.is_empty() {
            break;
        }
        total += page.len();
        if let Some(last) = page.last() {
            earliest = last.id.clone();
            cursor = Some(last.id.clone());
        }
        if page.len() < 200 {
            break;
        }
    }

    Ok((earliest, head, total))
}

fn percentile_ms(sorted: &[f64], p: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let rank = ((p * sorted.len() as f64).ceil() as usize).max(1);
    sorted[(rank - 1).min(sorted.len() - 1)]
}

fn round2(ms: f64) -> f64 {
    (ms * 100.0).round() / 100.0
}

async fn measure_endpoint(
    app: &axum::Router,
    cookie: &str,
    name: &str,
    path: &str,
    iterations: usize,
    max_p95_ms: f64,
) -> Result<EndpointMetrics, String> {
    let make_req = || {
        Request::builder()
            .method("GET")
            .uri(path)
            .header(header::COOKIE, cookie)
            .body(Body::empty())
            .map_err(|err| format!("failed to build request for '{path}': {err}"))
    };

    for _ in 0..WARMUP_ITERATIONS {
        let resp = app
            .clone()
            .oneshot(make_req()?)
            .await
            .map_err(|err| format!("warmup request failed for '{path}': {err}"))?;
        let status = resp.status();
        let _ = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .map_err(|err| format!("failed reading warmup body for '{path}': {err}"))?;
        if status != StatusCode::OK {
            return Err(format!("warmup '{path}' returned HTTP {status}"));
        }
    }

    let mut samples = Vec::with_capacity(iterations);
    let mut last_status = 200u16;
    for _ in 0..iterations {
        let req = make_req()?;
        let t0 = Instant::now();
        let resp = app
            .clone()
            .oneshot(req)
            .await
            .map_err(|err| format!("request failed for '{path}': {err}"))?;
        let status = resp.status();
        let _ = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .map_err(|err| format!("failed reading response body for '{path}': {err}"))?;
        let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;
        if status != StatusCode::OK {
            return Err(format!("endpoint '{path}' returned HTTP {status}"));
        }
        last_status = status.as_u16();
        samples.push(elapsed_ms);
    }

    samples.sort_by(|a, b| a.total_cmp(b));
    let p50 = percentile_ms(&samples, 0.50);
    let p95 = percentile_ms(&samples, 0.95);
    let p99 = percentile_ms(&samples, 0.99);
    let max = samples.last().copied().unwrap_or(0.0);
    let pass = p95 < max_p95_ms;

    Ok(EndpointMetrics {
        name: name.to_string(),
        path: path.to_string(),
        status: last_status,
        p50_ms: round2(p50),
        p95_ms: round2(p95),
        p99_ms: round2(p99),
        max_ms: round2(max),
        pass,
    })
}

/// Drive the five control-plane endpoints in-process and assert `p95 < max_p95_ms`.
pub async fn run(args: &BenchRunArgs) -> Result<(), String> {
    if args.iterations < 1 {
        return Err("--iterations must be at least 1".to_string());
    }
    if !(args.max_p95_ms.is_finite() && args.max_p95_ms > 0.0) {
        return Err("--max-p95-ms must be a positive finite number".to_string());
    }

    let config = AppConfig::from_env().map_err(|err| format!("configuration error: {err}"))?;
    let db_path = config.data_dir.join(DB_FILE_NAME);
    if !db_path.exists() {
        return Err(format!(
            "metadata store '{}' does not exist; run `calma bench seed` first",
            db_path.display()
        ));
    }

    let store = SqliteStore::connect(&db_path)
        .await
        .map_err(|err| format!("failed to open '{}': {err}", db_path.display()))?;

    let admin = match store
        .get_user_by_email(BENCH_ADMIN_EMAIL)
        .await
        .map_err(|err| format!("failed to look up benchmark admin: {err}"))?
    {
        Some(user) => user,
        None => {
            let users = store
                .list_users(Some(100), 0)
                .await
                .map_err(|err| format!("failed to list users: {err}"))?;
            users
                .into_iter()
                .find(|u| u.role == UserRole::Admin && !u.disabled)
                .ok_or_else(|| {
                    "no enabled admin user found; run `calma bench seed` first".to_string()
                })?
        }
    };

    let (early_commit_id, head_commit_id, commit_count) = find_commit_span(&store).await?;
    let head_assets = store
        .list_head_assets()
        .await
        .map_err(|err| format!("failed to list HEAD assets: {err}"))?;
    let asset_count = head_assets.len();

    let hot_dashboard_id = if head_assets
        .iter()
        .any(|a| a.asset_type == AssetKind::Dashboard && a.id == HOT_DASHBOARD_ID)
    {
        HOT_DASHBOARD_ID.to_string()
    } else {
        head_assets
            .iter()
            .find(|a| a.asset_type == AssetKind::Dashboard)
            .map(|a| a.id.clone())
            .ok_or_else(|| "no dashboard found in workspace".to_string())?
    };

    let now = Utc::now();
    let token = generate_session_token();
    let session = Session {
        id: token.token_sha256.clone(),
        user_id: admin.id,
        expires_at: fmt_ts(now + Duration::hours(1)),
        created_at: fmt_ts(now),
    };
    store
        .create_session(&session)
        .await
        .map_err(|err| format!("failed to create benchmark session: {err}"))?;

    let cookie = format!("{SESSION_COOKIE_NAME}={}", token.raw_cookie_value);
    let cipher = SecretCipher::from_key_bytes(config.master_key);
    let rate_limiter = LoginRateLimiter::new(MAX_LOGIN_FAILURES, LOGIN_RATE_WINDOW_SECS);
    let state = AppState::new(config, store.clone(), cipher, rate_limiter, None);
    let app = build_api_router(state);

    let targets = [
        ("GET /api/v1/workspace", "/api/v1/workspace".to_string()),
        ("GET /api/v1/dashboards", "/api/v1/dashboards".to_string()),
        (
            "GET /api/v1/commits?limit=50",
            "/api/v1/commits?limit=50".to_string(),
        ),
        (
            "GET /api/v1/commits/diff",
            format!("/api/v1/commits/diff?from={early_commit_id}&to={head_commit_id}"),
        ),
        (
            "GET /api/v1/blame",
            format!("/api/v1/blame?assetType=dashboard&assetId={hot_dashboard_id}"),
        ),
    ];

    let mut endpoints = Vec::with_capacity(targets.len());
    let mut run_error = None;
    for (name, path) in &targets {
        match measure_endpoint(&app, &cookie, name, path, args.iterations, args.max_p95_ms).await {
            Ok(m) => endpoints.push(m),
            Err(err) => {
                run_error = Some(err);
                break;
            }
        }
    }

    let _ = store.delete_session(&token.token_sha256).await;
    store.close().await;

    if let Some(err) = run_error {
        return Err(err);
    }

    let pass = endpoints.iter().all(|e| e.pass);
    let report = BenchReport {
        assets: asset_count,
        commits: commit_count,
        iterations: args.iterations,
        max_p95_ms: args.max_p95_ms,
        early_commit_id,
        head_commit_id,
        hot_dashboard_id,
        endpoints,
        pass,
    };

    let output = serde_json::to_string_pretty(&report).map_err(|err| err.to_string())?;
    println!("{output}");

    if !pass {
        let failing: Vec<String> = report
            .endpoints
            .iter()
            .filter(|e| !e.pass)
            .map(|e| {
                format!(
                    "{} ({:.2} ms >= {:.2} ms)",
                    e.name, e.p95_ms, args.max_p95_ms
                )
            })
            .collect();
        return Err(format!(
            "NFR-2 p95 threshold exceeded: {}",
            failing.join(", ")
        ));
    }

    Ok(())
}
