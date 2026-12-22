# Calma Spec 02 — Milestone M2 (Managed `uv` `dbt-core` Runner & Worker Isolation) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Build the managed Python/`uv` `dbt-core` runtime probe & air-gapped provisioner, isolated POSIX process-group subprocess runner with ephemeral `env_var` `profiles.yml`, async `DbtWorker` with 10 s heartbeat / 30 s `WORKER_LOST` lease recovery, run control API endpoints, and real-container `dbt-postgres` / `dbt-clickhouse` CI verification.

**Architecture:** Extend `calma-store::DbtRepo` with atomic SQLite WAL run-queue/lease primitives mirroring `SyncRepo`; add pure-Rust `runtime`, `runner`, and `worker` modules to `calma-dbt` (using `std::fs::File::lock()` for `dbt-venv.lock` and `libc::kill(-pgid, ...)` for POSIX process-group termination); wire `DbtWorker` into `calma-cli::server` alongside `SyncWorker` under `--role all` and `--role worker`; expose `/api/v1/dbt/runtime` and `/api/v1/dbt-projects/{id}/runs` / `/api/v1/dbt-runs/{runId}` endpoints in `calma-api`.

**Tech Stack:** Rust 2021 (`rustc 1.100.1`), `tokio`, `sqlx` (SQLite WAL), `axum 0.8`, `libc 0.2`, `calma-connector` (`ensure_host_allowed`, `EngineRegistry`, `decrypt_secret`), `uv`, `dbt-core` (`dbt-postgres`, `dbt-clickhouse`), `testcontainers` (PostgreSQL 16 + ClickHouse 24.8 LTS).

**Spec:** `docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md` (Approved 2026-12-22)

## Global Constraints

- **Zero Simulation (`NFR-7`):** All AC tests touching `dbt` execution or warehouse catalog sync MUST execute real `dbt-core` (`dbt-postgres`, `dbt-clickhouse`) against real `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8` containers pinned in `calma/ci/versions.toml`. Tiny fixture scripts are allowed ONLY in unit tests for timeout/signal/log-truncation edge cases.
- **Core Binary Independence (`FR-3`, `NFR-5`):** `calma` MUST boot and serve all Spec 01 + Spec 02 M1 features without Python or `uv` installed; missing runtime MUST fail subprocess runs with HTTP `503` and `ErrorCode::DbtRuntimeUnavailable`.
- **Zero Secret Leakage (`FR-6`, `NFR-1`):** Decrypted connector passwords, `CALMA_MASTER_KEY`, and `CALMA_BOOTSTRAP_TOKEN` MUST NEVER appear in `profiles.yml`, `calma.db`, `dbt_runs.log_tail`, `dbt_run_node_results.message`, or HTTP responses; child processes MUST use `Command::env_clear()` with only the minimal allowlist.
- **Bounded Memory & Timeouts (`NFR-3`, `NFR-4`):** `log_tail` MUST stream through a ring/tail buffer capped at `262,144` bytes (256 KiB) with `[...truncated <N> bytes...]` prefix; `timeout_secs` is bounded `1..=3600` (default `600`) with POSIX `process_group(0)` `SIGTERM` → 5 s → `SIGKILL`.
- **Low-RAM Build Hygiene (`NFR-8`):** Pure-Rust / existing workspace crates only (no new C/C++ build deps). Consolidate new API tests into existing `calma/crates/calma-api/tests/spec02_api_tests.rs` and `spec02_container_tests.rs` (do not create extra per-milestone test binaries in `calma-api`). Run local Cargo commands serially (`jobs = 2`).
- **RBAC & CSRF (`FR-16`):** All `/api/v1/dbt/*`, `/api/v1/dbt-projects/*`, `/api/v1/dbt-runs/*` routes require `admin` or `editor` (`viewer` gets `403 FORBIDDEN`) and Spec 01 CSRF `Origin`/`Referer` checks on mutating verbs.

## Review Focus

1. **Multi-byte UTF-8 boundary truncation in `BoundedLogTail` (`EC-8`):** Streaming raw bytes over 256 KiB can split a multi-byte UTF-8 character at the ring-buffer cut point; `finish()` MUST advance past leading UTF-8 continuation bytes so `String::from_utf8_lossy` never panics or corrupts output, and MUST redact secrets even if split across read chunks.
2. **TOCTOU on `local_path` between registration and execution (`FR-2`, M1 review note):** A symlink or `.py` model added to a `local_path` directory after `POST /api/v1/dbt-projects` MUST be caught by re-running `validate_local_project_dir` immediately before spawning `dbt`.
3. **ClickHouse / Postgres TLS & port defaults in ephemeral `profiles.yml` (`FR-6`):** `profiles.yml` must emit valid adapter-specific fields (`type: postgres` with `dbname`/`schema`/`sslmode` vs `type: clickhouse` with `database`/`schema`/`secure: true|false`, default port `5432` vs `8123`/`8443`) and quote YAML string values safely so special characters in `host`/`username`/`target_schema` cannot inject YAML keys.
4. **Partial `dbt build` / `dbt test` failure still persisting artifacts & refreshing catalog (`EC-4`, `FR-9`):** When `dbt build` exits non-zero because a test failed after materializing models, the worker MUST still parse `target/manifest.json` + `target/run_results.json`, persist `models_succeeded`/`tests_failed`, and refresh `data_source_tables` for materialized models.
5. **Cancellation race between `POST /cancel` and `DbtWorker` completion (`EC-7`, `EC-6`):** If a user cancels a `queued` run before claim, `claim_next_dbt_run` MUST skip it; if a user cancels a `running` run, `complete_dbt_run` MUST record `status = 'cancelled'` (never overwrite a cancelled run with `'success'`), and server `SIGTERM` MUST record `status = 'failed'` with `error_summary = 'SERVER_SHUTDOWN'`.

---

### Task 1: Store Run-Queue & Lease Operations (`calma-store`) + Pinned `[dbt]` Versions

**Files:**
- Modify: `calma/ci/versions.toml`
- Modify: `.github/workflows/ci.yml` (`spec-validate` step)
- Modify: `calma/crates/calma-store/src/models.rs`
- Modify: `calma/crates/calma-store/src/lib.rs`
- Modify: `calma/crates/calma-store/src/traits.rs`
- Modify: `calma/crates/calma-store/src/sqlite.rs`
- Test: `calma/crates/calma-store/tests/spec02_store_tests.rs`

**Interfaces:**
- Produces in `calma_store`:
  - `pub struct NewDbtRun { pub id: String, pub project_id: String, pub command: DbtCommand, pub select_expr: Option<String>, pub exclude_expr: Option<String>, pub full_refresh: bool, pub timeout_secs: i64, pub triggered_by: String, pub created_at: String }`
  - `pub struct DbtManifestSnapshot { pub manifest_hash: String, pub updated_at: String, pub nodes: Vec<DbtNodeRecord>, pub columns: Vec<DbtNodeColumnRecord> }`
  - `pub struct DbtRunCompletion { pub run_id: String, pub project_id: String, pub status: DbtRunStatus, pub log_tail: String, pub error_summary: Option<String>, pub finished_at: String, pub manifest_snapshot: Option<DbtManifestSnapshot>, pub node_results: Vec<DbtRunNodeResultRecord> }`
  - `DbtRepo` methods: `enqueue_dbt_run`, `claim_next_dbt_run`, `heartbeat_dbt_run`, `is_dbt_run_cancel_requested`, `request_cancel_dbt_run`, `complete_dbt_run`, `reap_stale_dbt_runs`.

- [ ] **Step 1: Add `[dbt]` pinned versions to `calma/ci/versions.toml` and validate in `.github/workflows/ci.yml`**

Pin `[dbt]` with `python = "3.12"`, `dbt_core = "1.11.6"`, `dbt_postgres = "1.10.0"`, `dbt_clickhouse = "1.10.0"`, and assert all four keys in the `spec-validate` Python check in `.github/workflows/ci.yml`.

- [ ] **Step 2: Write failing store tests in `calma/crates/calma-store/tests/spec02_store_tests.rs`**

Add `dbt_run_queue_claim_heartbeat_cancel_reap_and_completion_lifecycle` asserting:
- `enqueue_dbt_run` assigns `run_seq = 1`, `status = Queued`; a second concurrent `enqueue_dbt_run` on the same project fails with `409 ErrorCode::DbtAlreadyRunning`.
- `request_cancel_dbt_run` on a `Queued` run immediately transitions it to `Cancelled` (`finished_at.is_some()`), and `claim_next_dbt_run` returns `None`; calling `request_cancel_dbt_run` again returns `409 ErrorCode::Conflict` (`EC-7`, Review Focus #5).
- Enqueueing a new run gets `run_seq = 2`; `claim_next_dbt_run("w1", t1)` claims it (`Running`, `worker_id = Some("w1")`, `heartbeat_at = Some(t1)`).
- `heartbeat_dbt_run` returns `true` for `"w1"` and `false` for `"w2"`.
- `request_cancel_dbt_run` on a `Running` run sets `cancel_requested = true` while keeping `status = Running`; `is_dbt_run_cancel_requested` returns `true`.
- `reap_stale_dbt_runs(stale_before, now)` transitions a stale `Running` run to `Failed` with `error_summary = Some("WORKER_LOST")`, freeing the project to enqueue `run_seq = 3`.
- `complete_dbt_run` persists `models_succeeded`, `models_failed`, `tests_passed`, `tests_failed`, `log_tail`, `dbt_run_node_results`, and atomically replaces `dbt_nodes`/`dbt_node_columns` + `dbt_projects.last_manifest_hash` when `manifest_snapshot.is_some()`.

- [ ] **Step 3: Run test to verify RED**

Run: `cd calma && cargo test -p calma-store --test spec02_store_tests dbt_run_queue_claim_heartbeat_cancel_reap_and_completion_lifecycle`
Expected: FAIL to compile (`NewDbtRun` / `enqueue_dbt_run` not defined).

- [ ] **Step 4: Implement `NewDbtRun`, `DbtManifestSnapshot`, `DbtRunCompletion`, and `SqliteStore` `DbtRepo` methods**

In `models.rs`, `lib.rs`, `traits.rs`, and `sqlite.rs`:
- Use `BEGIN IMMEDIATE` for `enqueue_dbt_run`, `claim_next_dbt_run`, `request_cancel_dbt_run`, `complete_dbt_run`, and `reap_stale_dbt_runs`.
- Reuse a shared helper `tally_run_node_results(run_results: &[DbtRunNodeResultRecord]) -> (i64, i64, i64, i64)` across `record_artifact_import_snapshot` and `complete_dbt_run`.
- Map SQLite unique violation on `idx_dbt_runs_one_active` (and explicit pre-check) to `ApiError::new(409, ErrorCode::DbtAlreadyRunning, ...)`.

- [ ] **Step 5: Run store tests & clippy to verify GREEN, then commit**

Run: `cd calma && cargo test -p calma-store --test spec02_store_tests && cargo clippy -p calma-store --all-targets -- -D warnings`
Expected: All `spec02_store_tests` PASS, 0 clippy warnings.
Commit: `feat(calma-store): Spec 02 M2 — dbt run queue, leases, and cancel ops`

---

### Task 2: Runtime Probe, Air-Gapped `uv` Provisioning & Isolated Subprocess Runner (`calma-dbt`)

**Files:**
- Modify: `calma/Cargo.toml` (add `libc = "0.2"` to `[workspace.dependencies]` if not listed)
- Modify: `calma/crates/calma-dbt/Cargo.toml` (add `tokio`, `tracing`, `libc` under `[target.'cfg(unix)'.dependencies]`)
- Create: `calma/crates/calma-dbt/src/runtime.rs`
- Create: `calma/crates/calma-dbt/src/runner.rs`
- Modify: `calma/crates/calma-dbt/src/lib.rs`
- Test: `calma/crates/calma-dbt/tests/m2_dbt_runner_tests.rs`

**Interfaces:**
- Consumes: `calma_core::AppConfig`, `calma_store::{ConnectorRecord, DbtCommand}`, `crate::error::DbtError`.
- Produces in `calma_dbt`:
  - `pub enum DbtRuntimeMode { PreprovisionedPython, ManagedUv, Unavailable }`
  - `pub struct DbtRuntimeStatus { pub available: bool, pub mode: DbtRuntimeMode, pub offline_mode: bool, pub python_version: Option<String>, pub dbt_core_version: Option<String>, pub installed_adapters: Vec<String>, pub last_error: Option<String> }`
  - `pub struct ResolvedDbtRuntime { pub python_bin: PathBuf, pub venv_dir: Option<PathBuf>, pub mode: DbtRuntimeMode }`
  - `pub fn probe_dbt_runtime(config: &AppConfig) -> DbtRuntimeStatus`
  - `pub fn resolve_or_provision_runtime(config: &AppConfig, required_adapter: &str) -> Result<ResolvedDbtRuntime, DbtError>`
  - `pub fn validate_dbt_selector(raw: Option<&str>, field_name: &str) -> Result<Option<String>, DbtError>`
  - `pub fn render_ephemeral_profiles_yml(profile_name: &str, connector: &ConnectorRecord, target_schema: &str, threads: i64) -> Result<String, DbtError>`
  - `pub fn check_packages_yml_policy(project_dir: &Path, allow_network_packages: bool, offline_mode: bool) -> Result<bool, DbtError>`
  - `pub struct BoundedLogTail` (`MAX_LOG_TAIL_BYTES = 262_144`)
  - `pub enum SubprocessOutcome { Exited { code: i32 }, TimedOut, Cancelled, ServerShutdown }`
  - `pub struct SubprocessResult { pub outcome: SubprocessOutcome, pub log_tail: String }`
  - `pub async fn run_dbt_subprocess(spec: SubprocessSpec, cancel_rx: watch::Receiver<CancelReason>) -> Result<SubprocessResult, DbtError>`

- [ ] **Step 1: Write failing unit tests in `calma/crates/calma-dbt/tests/m2_dbt_runner_tests.rs`**

Cover:
- `selector_validation_rejects_flag_and_shell_injection` (`AC-5`: accepts `"stg_orders"`, `"+fct_sales+"`, `"tag:daily,model_a"`; rejects `"--profiles-dir=/etc"`, `"-s foo"`, `"stg_orders; rm -rf /"`, `""`, 257-char string).
- `ephemeral_profiles_yml_uses_env_var_and_escapes_yaml_values` (`AC-4`, Review Focus #3: Postgres + ClickHouse with TLS, verifies `{{ env_var('CALMA_DBT_TARGET_PASSWORD') }}`, never contains plaintext password, parses cleanly with `serde_norway`).
- `packages_yml_policy_blocks_network_by_default_and_offline` (`EC-10`: `packages.yml` without `dbt_packages/` fails when `!allow_network_packages` or `offline_mode`; passes when `dbt_packages/` exists or `allow_network_packages && !offline_mode`).
- `bounded_log_tail_truncates_over_256kib_utf8_safely_and_redacts_split_secrets` (`EC-8`, Review Focus #1: feeds >512 KiB including multi-byte UTF-8 and secret split across chunk boundaries; output `<= 262,144` bytes + prefix `[...truncated <N> bytes...]`, zero occurrences of secret).
- `runtime_probe_and_offline_missing_python_returns_unavailable` (`AC-1`, `EC-5`: `CALMA_PYTHON=/nonexistent` + `CALMA_DBT_OFFLINE=true` → `probe_dbt_runtime` returns `available: false`, `mode: Unavailable`; `resolve_or_provision_runtime` returns `DbtError::RuntimeUnavailable`; concurrent lock test on `dbt-venv.lock` serializes two threads).
- `subprocess_runner_env_clear_timeout_process_group_kill_and_cancel` (`AC-4`, `AC-7`, `EC-6`, `EC-7`: tiny POSIX `/bin/sh` fixture script spawning a grandchild `sleep 60` verifies `CALMA_MASTER_KEY`/`CALMA_BOOTSTRAP_TOKEN` absent, `CALMA_DBT_TARGET_PASSWORD` present, timeout kills entire process group leaving grandchild dead, cancel returns `SubprocessOutcome::Cancelled`, shutdown returns `SubprocessOutcome::ServerShutdown`).

- [ ] **Step 2: Run test to verify RED**

Run: `cd calma && cargo test -p calma-dbt --test m2_dbt_runner_tests`
Expected: FAIL to compile (`runtime` / `runner` symbols not defined).

- [ ] **Step 3: Implement `runtime.rs` and `runner.rs` in `calma-dbt`**

- `runtime.rs`:
  - Read pinned versions via `include_str!("../../../ci/versions.toml")` (or `const` synced with `versions.toml` + unit test asserting equality with `versions.toml`!).
  - `probe_dbt_runtime`: checks `CALMA_PYTHON` first (if set), else `CALMA_DATA_DIR/dbt-venv/bin/python`, runs a tiny `-c` introspection script (`sys.version_info`, `dbt.version.__version__`, `importlib.util.find_spec("dbt.adapters.postgres")`, `importlib.util.find_spec("dbt.adapters.clickhouse")`) with a 10 s timeout and zero side effects.
  - `resolve_or_provision_runtime`: if `CALMA_PYTHON` set, verify interpreter + `dbt-core` + `required_adapter` or return `DbtError::RuntimeUnavailable` listing missing package; else acquire `File::lock()` on `CALMA_DATA_DIR/dbt-venv.lock`, reuse `dbt-venv` if valid, otherwise fail closed if `dbt_offline && uv_find_links.is_none()`, else invoke `uv venv` + `uv pip install` (with `--no-index --find-links` when `uv_find_links` set).
- `runner.rs`:
  - `BoundedLogTail`: tracks total bytes seen, keeps trailing `MAX_LOG_TAIL_BYTES` (262,144) in a `VecDeque<u8>`, advances past UTF-8 continuation bytes (`(b & 0xC0) == 0x80`), redacts secrets, prepends `[...truncated <N> bytes...]\n` when truncated.
  - `run_dbt_subprocess`: `Command::env_clear()`, minimal allowlist env (`PATH`, `HOME`, `TMPDIR`, `VIRTUAL_ENV`, `PYTHONIOENCODING=utf-8`, `DO_NOT_TRACK=1`, `DBT_SEND_ANONYMOUS_USAGE_STATS=false`, `CALMA_DBT_TARGET_PASSWORD`), `#[cfg(unix)] cmd.process_group(0)`, concurrent stdout+stderr reader tasks feeding `BoundedLogTail`, `tokio::select!` over `child.wait()`, wall-clock timeout, and `cancel_rx`, terminating via `kill(-(pid as i32), SIGTERM)` → 5 s → `kill(-(pid as i32), SIGKILL)`.

- [ ] **Step 4: Run `calma-dbt` tests & clippy to verify GREEN, then commit**

Run: `cd calma && cargo test -p calma-dbt && cargo clippy -p calma-dbt --all-targets -- -D warnings`
Expected: All tests in `m1_dbt_unit_tests` + `m2_dbt_runner_tests` PASS, 0 clippy warnings.
Commit: `feat(calma-dbt): Spec 02 M2 — runtime probe, uv provisioner, and isolated runner`

---

### Task 3: `DbtWorker` Loop & `calma-cli` Server Integration (`calma-dbt` + `calma-cli`)

**Files:**
- Create: `calma/crates/calma-dbt/src/worker.rs`
- Modify: `calma/crates/calma-dbt/src/lib.rs`
- Modify: `calma/crates/calma-cli/Cargo.toml` (add `calma-dbt = { workspace = true }`)
- Modify: `calma/crates/calma-cli/src/server.rs`
- Test: `calma/crates/calma-dbt/tests/m2_dbt_runner_tests.rs`

**Interfaces:**
- Consumes: `calma_store::{DbtRepo, ConnectorRepo}`, `calma_connector::{ensure_host_allowed, decrypt_secret, EngineRegistry}`, `calma_core::{AppConfig, SecretCipher}`, `crate::{runtime, runner, artifacts, local_path}`.
- Produces:
  - `pub struct DbtWorkerConfig { pub worker_id: String, pub poll_interval: Duration, pub heartbeat_interval: Duration, pub stale_threshold: Duration }`
  - `pub struct DbtWorker<S>` with `pub fn new(store: Arc<S>, config: AppConfig, cipher: Arc<SecretCipher>, worker_config: DbtWorkerConfig) -> Self` and `pub async fn run(self, shutdown: watch::Receiver<bool>) -> Result<(), DbtError>` and `pub async fn run_once(&self, shutdown: &watch::Receiver<bool>) -> Result<bool, DbtError>`.

- [ ] **Step 1: Write failing worker unit tests in `calma/crates/calma-dbt/tests/m2_dbt_runner_tests.rs`**

Add `dbt_worker_enforces_host_allowlist_toctou_local_path_and_reaps_stale_runs` asserting:
- `DbtWorker::run_once` rejects a run whose target connector host was removed from `CALMA_CONNECTOR_HOST_ALLOWLIST` (`EC-9`), marking `status = Failed` with redacted error summary without spawning `dbt`.
- `DbtWorker::run_once` rejects a `local_path` project if a `.py` model was added under `models/` after registration (Review Focus #2 TOCTOU).
- `DbtWorker` reaps a stale `running` row with `heartbeat_at` > 30 s ago as `Failed` with `error_summary = "WORKER_LOST"` (`AC-7`).

- [ ] **Step 2: Run test to verify RED**

Run: `cd calma && cargo test -p calma-dbt --test m2_dbt_runner_tests dbt_worker_enforces_host_allowlist_toctou_local_path_and_reaps_stale_runs`
Expected: FAIL to compile (`DbtWorker` not defined).

- [ ] **Step 3: Implement `DbtWorker` in `calma/crates/calma-dbt/src/worker.rs` and wire into `calma-cli/src/server.rs`**

- Mirror `SyncWorker` (`poll_interval = 1s`, `heartbeat_interval = 10s`, `stale_threshold = 30s`, `spawn_heartbeat`, `spawn_reaper`, periodic cancel-request check every 500 ms).
- Ephemeral `CALMA_DATA_DIR/dbt/runs/<run_id>/profiles/` (mode `0700`) guarded by an RAII `Drop` cleanup struct so `profiles/` is always removed on exit/error/panic (`AC-4`).
- Read `profile` name from `dbt_project.yml` (falling back to `dbt_project_name` / `"default"`), render `profiles.yml`, run `dbt deps` only when `check_packages_yml_policy` returns `Ok(true)`, then execute `python -m dbt.cli.main <command> --project-dir <src> --profiles-dir <profiles> --target-path <run_dir/target> --log-path <run_dir/logs>` (+ `--select`, `--exclude`, `--full-refresh` on `run`/`build`).
- On completion (including non-zero exit from `dbt test` / `dbt build`, `EC-4`, Review Focus #4), parse `<run_dir>/target/manifest.json` and `<run_dir>/target/run_results.json` if present, redact secret from logs & messages, persist via `store.complete_dbt_run(...)`, and on `run`/`build`/`seed` (when not cancelled/shutdown) refresh `data_source_tables` via `EngineRegistry::with_default_engines().engine_for(...)` + `discover_tables` + `store.replace_discovered_tables(...)` (`AC-3`, `FR-9`).
- In `calma-cli/src/server.rs`, spawn `DbtWorker` alongside `SyncWorker` in both `Role::Worker` and `Role::All`, draining both within `config.shutdown_timeout_secs` on `SIGTERM`/`SIGINT` (`EC-6`).

- [ ] **Step 4: Run tests & clippy to verify GREEN, then commit**

Run: `cd calma && cargo test -p calma-dbt && cargo check -p calma-cli && cargo clippy -p calma-dbt -p calma-cli --all-targets -- -D warnings`
Expected: PASS, 0 warnings.
Commit: `feat(calma-dbt): Spec 02 M2 — DbtWorker lease loop and calma-cli wiring`

---

### Task 4: Runtime Probe & Run Queue HTTP Endpoints (`calma-api`)

**Files:**
- Modify: `calma/crates/calma-api/src/routes/dbt.rs`
- Modify: `calma/crates/calma-api/src/routes/mod.rs`
- Test: `calma/crates/calma-api/tests/spec02_api_tests.rs`

**Interfaces:**
- Routes added in `build_api_router`:
  - `GET /api/v1/dbt/runtime` → `dbt::get_dbt_runtime`
  - `POST /api/v1/dbt-projects/{id}/runs` → `dbt::trigger_dbt_run` (optional `?wait=true`, bounded 30 s)
  - `GET /api/v1/dbt-projects/{id}/runs` → `dbt::list_dbt_runs`
  - `GET /api/v1/dbt-runs/{run_id}` → `dbt::get_dbt_run`
  - `POST /api/v1/dbt-runs/{run_id}/cancel` → `dbt::cancel_dbt_run`

- [ ] **Step 1: Write failing API tests in `calma/crates/calma-api/tests/spec02_api_tests.rs`**

Add `ac_01_ac_05_and_ec_07_runtime_probe_run_queue_selector_and_cancel_api` asserting:
- `AC-1`: With `CALMA_DBT_OFFLINE=true` and `CALMA_PYTHON=/nonexistent`, `GET /api/v1/health` & `GET /api/v1/workspace` return `200`, `GET /api/v1/dbt/runtime` returns `200` with `available: false, mode: "unavailable", offlineMode: true`, artifact import returns `200`, and `POST /api/v1/dbt-projects/{id}/runs` returns `503` with `code: "DBT_RUNTIME_UNAVAILABLE"`.
- `AC-5`: Selector `"--profiles-dir=/etc"` and `"stg_orders; rm -rf /"` return `400 VALIDATION_ERROR`; `command: "artifact_import"` returns `400`; when runtime is available (or using a dummy python fixture in unit config for queue testing), enqueueing `R1` returns `202 Accepted`, and enqueueing `R2` while `R1` is `queued` returns `409 DBT_ALREADY_RUNNING`.
- `EC-7`: `POST /api/v1/dbt-runs/{r1}/cancel` cancels `queued` `R1` (`status: "cancelled"`); calling cancel again returns `409 CONFLICT`; `GET /api/v1/dbt-projects/{id}/runs` and `GET /api/v1/dbt-runs/{r1}` return expected DTOs; `viewer` gets `403` on all 5 new endpoints; missing `Origin` gets `403` on `POST` routes.

- [ ] **Step 2: Run test to verify RED**

Run: `cd calma && cargo test -p calma-api --test spec02_api_tests ac_01_ac_05_and_ec_07_runtime_probe_run_queue_selector_and_cancel_api`
Expected: FAIL (404 on unmounted routes).

- [ ] **Step 3: Implement the 5 route handlers in `calma/crates/calma-api/src/routes/dbt.rs` and register in `routes/mod.rs`**

- `trigger_dbt_run`: reject `DbtCommand::ArtifactImport` (`400`), validate `select`/`exclude` via `validate_dbt_selector` (`400`), validate `timeout_secs` (`1..=3600`), verify project exists (`404`) and bundle/local_path is ready, check runtime availability (if `probe_dbt_runtime` reports `!available` AND (`dbt_offline && uv_find_links.is_none()` OR `python_bin.is_some()`), return `503 DBT_RUNTIME_UNAVAILABLE`), enqueue via `store.enqueue_dbt_run` (`409 DBT_ALREADY_RUNNING`), audit `dbt_run.enqueue`, optionally poll up to 30 s when `?wait=true` is set.
- `get_dbt_run`: return `DbtRunDetailDto` matching Spec 02 API contract (`camelCase`, `logTail`, `nodeResults`).
- `cancel_dbt_run`: call `store.request_cancel_dbt_run`, audit `dbt_run.cancel`, return `DbtRunSummaryDto`.

- [ ] **Step 4: Run API tests & clippy to verify GREEN, then commit**

Run: `cd calma && cargo test -p calma-api --test spec02_api_tests && cargo clippy -p calma-api --lib -- -D warnings`
Expected: All tests in `spec02_api_tests` PASS, 0 clippy warnings.
Commit: `feat(calma-api): Spec 02 M2 — runtime probe, run queue, and cancel routes`

---

### Task 5: Real-Container `dbt-postgres` & `dbt-clickhouse` AC Tests & CI Wiring

**Files:**
- Modify: `calma/crates/calma-api/tests/spec02_container_tests.rs`
- Modify: `.github/workflows/ci.yml` (`container-tests` job: install `uv`, build cached pinned `dbt` venv from `calma/ci/versions.toml`, export `CALMA_PYTHON`)

**Interfaces:**
- Consumes: `calma_dbt::{DbtWorker, DbtWorkerConfig}`, `calma_api::build_api_router`, `testcontainers_modules::{postgres::Postgres, clickhouse::ClickHouse}`.

- [ ] **Step 1: Add `#[ignore]` real-container tests in `calma/crates/calma-api/tests/spec02_container_tests.rs`**

Add:
- `ac_03_and_ac_04_real_dbt_postgres_and_clickhouse_build_with_secret_isolation`:
  - Starts real PostgreSQL 16 (password `"SuperS3cretDbtPass!99"`, seeded `public.raw_orders`) and ClickHouse 24.8 LTS (`analytics.raw_orders`).
  - Sets `CALMA_MASTER_KEY` and `CALMA_BOOTSTRAP_TOKEN` in process env, starts `DbtWorker` against `SqliteStore`.
  - Uploads real `.tar.gz` `dbt` projects for both Postgres and ClickHouse (with `stg_orders` view, `fct_daily_revenue` table, `not_null`/`unique` schema tests).
  - Calls `POST /api/v1/dbt-projects/{id}/runs` (`{"command":"build"}`), waits for `status: "success"`, queries `fct_daily_revenue` via `POST /api/v1/query/execute` asserting exact aggregated totals, verifies `data_source_tables` contains `stg_orders` and `fct_daily_revenue` (`AC-3`), verifies ephemeral `profiles/` dir is deleted, and verifies `"SuperS3cretDbtPass!99"` never appears in `calma.db`, `logTail`, or HTTP responses (`AC-4`).
- `ac_07_and_ec_04_real_dbt_postgres_timeout_and_failing_test_artifacts`:
  - Runs a `dbt` Postgres model executing `SELECT pg_sleep(60)` with `timeoutSecs: 3` → asserts `status: "failed"`, `errorSummary` contains `"DBT_RUN_TIMEOUT"` (`AC-7`).
  - Runs `dbt test` with a deliberately failing `not_null` test → asserts `status: "failed"` while `tests_failed >= 1` and `nodeResults` + `GET /api/v1/dbt-projects/{id}/nodes` still persisted (`EC-4`).

- [ ] **Step 2: Wire pinned `uv` + `dbt` venv into `.github/workflows/ci.yml` `container-tests`**

In `.github/workflows/ci.yml` `container-tests`, install `uv`, read `[dbt]` pins from `calma/ci/versions.toml`, create/cache `.dbt-ci-venv` with `dbt-core`, `dbt-postgres`, `dbt-clickhouse`, and set `CALMA_PYTHON` when running `spec02_container_tests`.

- [ ] **Step 3: Compile-check container tests, run full local unit/API tests, commit, push, and verify CI 5/5 green**

Run: `cd calma && cargo fmt --all && cargo test -p calma-api --test spec02_container_tests --no-run && cargo clippy --workspace --all-targets -- -D warnings`
Commit: `test(calma-api): Spec 02 M2 — real dbt-postgres/clickhouse container AC tests`
Push to `origin/feat/spec-02-dbt-lineage` and verify all 5 GitHub Actions jobs pass (including `AC-3`, `AC-4`, `AC-7`, `EC-4` in `Real-Container AC Tests`).
