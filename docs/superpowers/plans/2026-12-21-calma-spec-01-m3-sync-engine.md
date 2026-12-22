# Calma Spec 01 — Milestone M3 (Sync Engine) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship Milestone M3 of Calma Spec 01: a native Rust Apache Arrow streaming sync engine (`PostgreSQL → ClickHouse`) with an async SQLite-backed job queue, atomic worker leasing & crash recovery (`WORKER_LOST`), `incremental` (with late-commit lookback & null-cursor accounting) and `full_snapshot` (staging + `EXCHANGE TABLES`) modes, schema-drift protection, HTTP API, SPA UI, and real-container CI verification.

**Architecture:** A focused new crate `calma-sync` owns the PostgreSQL→Arrow→ClickHouse type mapper, schema-drift evaluator, ClickHouse ArrowStream writer (including staging/exchange swaps), PostgreSQL `REPEATABLE READ` / incremental streaming reader, and the `SyncWorker` lease loop. `calma-store` adds migration `0002_m3_sync_engine.sql` (`sync_pipelines`, `sync_runs` with a partial unique index enforcing at most one active run per pipeline) and the `SyncRepo` trait. `calma-api` exposes `/api/v1/sync-pipelines*` (replacing `rbac_stubs::sync_pipelines`) and blocks deleting connectors still referenced by pipelines (`409 Conflict`). `calma-cli` runs `SyncWorker` under `--role worker` and `--role all` with graceful drain on `SIGTERM`/`SIGINT`.

**Tech Stack:** Rust stable (2021 edition), `axum`, `tokio`, `sqlx` (`sqlite` + `postgres`), `arrow 60` (`arrow-ipc` `StreamWriter`), `reqwest` (`rustls-tls`), `testcontainers` (`postgres:16-alpine` & `clickhouse/clickhouse-server:24.8`), Vite + React 19 + TypeScript, Playwright E2E.

**Spec:**
- Approved Spec (EN): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`
- Approved Spec (ID): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.id.md`
- M3 Scope: **FR-11, FR-12, FR-13, FR-19**, **EC-6, EC-10, EC-14**, **NFR-3, NFR-9, NFR-10, NFR-11**
- M3 Exit Gate: **AC-8, AC-9, AC-14** (`docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md:160-206`)

## Global Constraints

- **Zero simulation (`NFR-9`)**: Every AC test (`AC-8`, `AC-9`, `AC-14`, `EC-6`, `EC-14`) runs against real `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8` containers pinned in `calma/ci/versions.toml`. Mocked database clients are forbidden in AC tests; pure unit tests (type mapper, DDL builder, drift detector) may use fixtures.
- **ReplacingMergeTree engine (`FR-11`)**: Auto-created ClickHouse target tables MUST use `ENGINE = ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (<primaryKey>)` with `_calma_version UInt64` (set to monotonic `sync_runs.run_seq`) and `_calma_is_deleted UInt8 DEFAULT 0` (written as `0` in Spec 01).
- **Secrets & SSRF (`NFR-1`, `FR-6`, `EC-13`)**: Passwords are decrypted only inside `calma-sync` via `calma_connector::decrypt_secret`, sent to ClickHouse strictly via `X-ClickHouse-User`/`X-ClickHouse-Key` headers (never URLs), sanitized via `sanitize_error_with_secret` before persisting `error_summary`, and every resolved address is verified with `ensure_host_allowed` immediately before opening a socket (HTTP redirects disabled via `Policy::none()`).
- **Memory bound (`NFR-3`, `NFR-10`)**: Syncing a 1,000,000-row PostgreSQL table MUST stream bounded Arrow `RecordBatch` chunks (default 10,000 rows) without exceeding `512 MiB` resident memory (`VmRSS`) above baseline, measured via `/proc/self/status` and recorded in M3 sign-off.
- **No silent type loss (`FR-11`, `FR-13`)**: Unsupported PostgreSQL types (arrays, ranges, `INTERVAL`, `BYTEA`, enums, custom domains) MUST fail early at pipeline creation with `400 VALIDATION_ERROR` listing column names unless explicitly listed in `excludeColumns`. `NUMERIC(p,s)` with `p <= 76` maps to `Decimal(p,s)`; unconstrained `NUMERIC` maps to `String` and is surfaced in pipeline details/preview.
- **Cursor safety (`FR-12`, `EC-6`, `AC-9`)**: `last_cursor_value` advances ONLY after ClickHouse acknowledges all writes and the run ends in `success` with at least one non-null cursor value. Empty tables (`0` rows), failed runs, `WORKER_LOST`, and `paused_schema_drift` MUST leave `last_cursor_value` untouched.
- **Atomic single-active-run & worker claim (`FR-12`, `FR-19`, `EC-10`)**: Enforced at SQLite level via partial unique index `WHERE status IN ('queued', 'running')` and conditional `UPDATE ... WHERE status = 'queued'`. Heartbeat interval `<= 10s`; runs with `heartbeat_at` older than `3 × interval` are marked `failed` with `error_summary = 'WORKER_LOST'`.
- **Single-instance Cargo builds on constrained hosts**: Run `cargo` locally with `-j 1` (workspace `[profile.dev.package."*"] debug = 0` is already active in `calma/Cargo.toml`).

## Review Focus

1. **Identifier injection in generated PG/ClickHouse DDL & SELECT SQL (`FR-11`, `FR-12`)**: Source schema/table, target database/table, primary key columns, and cursor column names are interpolated into SQL (`CREATE TABLE`, `EXCHANGE TABLES`, `SELECT ... ORDER BY`). Every identifier MUST pass strict validation and dialect-proper quoting (`"..."` for PG, `` `...` `` for ClickHouse) so malicious names like `orders; DROP TABLE x` fail with `400 VALIDATION_ERROR`.
2. **Staged `full_snapshot` failure leaves no orphan table & preserves live target (`FR-12`, `EC-14`)**: If writing to `<target>__calma_staging_<run_seq>` fails mid-stream, the existing live `<target>` table MUST remain untouched and the staging table MUST be dropped on cleanup; a non-`Atomic` ClickHouse database MUST be rejected at pipeline creation (`400 VALIDATION_ERROR`) before any run executes.
3. **Late-commit lookback boundary arithmetic & NULL cursor isolation (`FR-12`, `AC-14`)**: Re-reading `cursor >= last_cursor_value - cursorLookback` MUST NOT select `NULL` cursor rows (which are counted separately in `rows_skipped_null_cursor`), MUST handle `timestamp`, `int64`, and `text` cursor types accurately, and MUST still advance `last_cursor_value` cleanly even when all rows in a window are duplicates of previously synced rows.
4. **Concurrent worker claim & crash recovery race (`FR-19`, `AC-14`)**: Two workers polling simultaneously MUST never execute the same `sync_runs` row; a `SIGKILL`-ed worker's stuck `running` row MUST be reaped as `failed` (`WORKER_LOST`) after `3 × heartbeat_interval`, releasing the partial unique index so the next `POST /run` succeeds with `202` instead of stuck `409`.
5. **Connector deletion referential integrity (`FR-6`)**: Deleting a PostgreSQL or ClickHouse connector still referenced as `source_connector_id` or `target_connector_id` by any `sync_pipelines` row MUST return `409 Conflict` listing the blocking pipeline IDs in `error.details`.

## File Map

```text
calma/Cargo.toml                                          # Task 2: add crates/calma-sync to workspace
calma/crates/calma-store/migrations/0002_m3_sync_engine.sql # Task 1: sync_pipelines & sync_runs schema
calma/crates/calma-store/src/{models.rs,traits.rs,sqlite.rs,lib.rs} # Task 1: SyncRepo & models
calma/crates/calma-connector/src/postgres.rs              # Task 4: pub(crate)/pub helpers for connect options
calma/crates/calma-sync/                                  # Task 2–5: new crate — native Arrow sync engine
  Cargo.toml
  src/lib.rs                                              # public exports
  src/error.rs                                            # SyncError → ApiError mapping
  src/types.rs                                            # Task 2: PG→Arrow→ClickHouse type mapping
  src/schema.rs                                           # Task 2: DDL builder, identifier guard & drift engine
  src/clickhouse_writer.rs                                # Task 3: Atomic DB check, ArrowStream insert, staging/exchange
  src/pg_reader.rs                                        # Task 4: PG introspection & bounded Arrow batch stream
  src/executor.rs                                         # Task 4: end-to-end pipeline run orchestrator
  src/worker.rs                                           # Task 5: SyncWorker claim, heartbeat, stale reaper
  tests/m3_sync_tests.rs                                  # Task 7: real-container AC-8/AC-9/AC-14/EC-6/EC-14 + NFR-3
calma/crates/calma-cli/Cargo.toml                         # Task 5: depend on calma-sync
calma/crates/calma-cli/src/server.rs                      # Task 5: wire SyncWorker into --role worker & --role all
calma/crates/calma-api/Cargo.toml                         # Task 6: depend on calma-sync
calma/crates/calma-api/src/routes/sync_pipelines.rs       # Task 6: CRUD + /run + /runs handlers
calma/crates/calma-api/src/routes/{mod.rs,rbac_stubs.rs,connectors.rs} # Task 6: route wiring + connector delete 409
calma/crates/calma-api/tests/{m1_api_tests.rs,m3_api_tests.rs} # Task 6: update M1 stub test + M3 API tests
.github/workflows/ci.yml                                  # Task 7: run m3_sync_tests in container-tests job
calma/web/src/{api.ts,SyncPipelinesPanel.tsx,App.tsx}     # Task 8: Sync Pipelines SPA tab
calma/web/e2e/calma-m1-m2.spec.ts                         # Task 8: extend Playwright E2E for Sync Pipelines tab
calma/README.md                                           # Task 8: M3 sync engine & worker docs
```

---

### Task 1: SQLite Schema (`0002_m3_sync_engine.sql`) & `SyncRepo` in `calma-store`

**Files:**
- Create: `calma/crates/calma-store/migrations/0002_m3_sync_engine.sql`
- Modify: `calma/crates/calma-store/src/models.rs`
- Modify: `calma/crates/calma-store/src/traits.rs`
- Modify: `calma/crates/calma-store/src/sqlite.rs`
- Modify: `calma/crates/calma-store/src/lib.rs`
- Test: `calma/crates/calma-store/tests/sync_store_tests.rs`

**Interfaces:**
- Consumes: `SqliteStore`, `ConnectorRepo`, `UserRepo`, `ApiError`, `ErrorCode` (`SyncAlreadyRunning`, `Conflict`, `NotFound`, `ValidationError`).
- Produces:
  - Models: `SyncMode`, `CursorType`, `SchemaPolicy`, `SyncRunStatus`, `SyncPipeline`, `SyncRun`, `SyncRunCompletion`.
  - Trait `SyncRepo`:
    - `create_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<(), ApiError>`
    - `get_sync_pipeline(&self, id: &str) -> Result<Option<SyncPipeline>, ApiError>`
    - `list_sync_pipelines(&self) -> Result<Vec<SyncPipeline>, ApiError>`
    - `list_sync_pipelines_for_connector(&self, connector_id: &str) -> Result<Vec<String>, ApiError>`
    - `update_sync_pipeline(&self, pipeline: &SyncPipeline) -> Result<bool, ApiError>`
    - `delete_sync_pipeline(&self, id: &str) -> Result<bool, ApiError>`
    - `enqueue_sync_run(&self, pipeline_id: &str, triggered_by: &str, now: &str) -> Result<SyncRun, ApiError>`
    - `claim_next_queued_run(&self, worker_id: &str, now: &str) -> Result<Option<SyncRun>, ApiError>`
    - `heartbeat_sync_run(&self, run_id: &str, worker_id: &str, now: &str) -> Result<bool, ApiError>`
    - `reap_stale_runs(&self, stale_before: &str, now: &str) -> Result<Vec<String>, ApiError>`
    - `complete_sync_run(&self, completion: &SyncRunCompletion) -> Result<(), ApiError>`
    - `get_sync_run(&self, run_id: &str) -> Result<Option<SyncRun>, ApiError>`
    - `list_sync_runs(&self, pipeline_id: &str, limit: i64) -> Result<Vec<SyncRun>, ApiError>`
    - `has_active_sync_run(&self, pipeline_id: &str) -> Result<bool, ApiError>`

- [ ] **Step 1: Write failing store integration tests in `calma/crates/calma-store/tests/sync_store_tests.rs`**

Cover:
1. Pipeline CRUD + duplicate name returns `409 Conflict` + `list_sync_pipelines_for_connector` finds pipelines referencing either source or target connector (Review Focus #5).
2. `enqueue_sync_run` allocates `run_seq = 1`, rejects a second concurrent enqueue with `ErrorCode::SyncAlreadyRunning` (`409`), and after completion allocates `run_seq = 2`.
3. Concurrent `claim_next_queued_run` from two tasks (`tokio::join!`) yields `Some(run)` for exactly one worker and `None` for the other (Review Focus #4).
4. `reap_stale_runs` marks a `running` run with old `heartbeat_at` as `failed` with `error_summary = Some("WORKER_LOST")`, leaves `last_cursor_value` intact, and allows a fresh `enqueue_sync_run` (`run_seq = 2`) without `409`.
5. `complete_sync_run` advances `last_cursor_value` on `success` with `cursor_after: Some(...)`, preserves previous `last_cursor_value` when `cursor_after: None` (`EC-6`), and preserves `last_cursor_value` on `paused_schema_drift` (`AC-9`) and `failed`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-store --test sync_store_tests -j 1`
Expected: FAIL (compile error: `SyncRepo` / `SyncPipeline` not defined)

- [ ] **Step 3: Create `calma/crates/calma-store/migrations/0002_m3_sync_engine.sql`**

Create `sync_pipelines` and `sync_runs` matching the spec's exact columns, `CHECK` constraints, `UNIQUE (pipeline_id, run_seq)`, and partial unique index `CREATE UNIQUE INDEX IF NOT EXISTS idx_sync_runs_one_active ON sync_runs (pipeline_id) WHERE status IN ('queued', 'running');` plus `idx_sync_runs_queue` on `(status, created_at)` and `idx_sync_pipelines_connectors` on source/target connector IDs.

- [ ] **Step 4: Implement models, `SyncRepo` trait, and `SqliteStore` implementation**

Key details:
- `enqueue_sync_run` runs in a SQLite transaction: verifies pipeline exists (`404 NotFound` if missing), computes `SELECT COALESCE(MAX(run_seq), 0) + 1 FROM sync_runs WHERE pipeline_id = ?`, inserts row with `status = 'queued'`, and maps unique-constraint violation on `idx_sync_runs_one_active` to `ApiError::new(409, ErrorCode::SyncAlreadyRunning, ...)`.
- `claim_next_queued_run` atomically runs:
  `UPDATE sync_runs SET status = 'running', worker_id = ?, heartbeat_at = ?, started_at = ? WHERE id = (SELECT id FROM sync_runs WHERE status = 'queued' ORDER BY created_at ASC LIMIT 1) AND status = 'queued' RETURNING ...`
- `complete_sync_run` runs in a transaction: updates `sync_runs` row, and ONLY if `completion.status == SyncRunStatus::Success` updates `sync_pipelines.last_cursor_value = COALESCE(?, last_cursor_value)` and `target_schema_snapshot_json = COALESCE(?, target_schema_snapshot_json)`.

- [ ] **Step 5: Run tests and clippy**

Run: `cd calma && cargo clippy -p calma-store --all-targets -j 1 -- -D warnings && cargo test -p calma-store -j 1`
Expected: PASS (0 warnings, all store tests green)

- [ ] **Step 6: Commit**

```bash
git add calma/crates/calma-store
git commit -m "feat(calma): M3 task 1 — sync_pipelines/sync_runs SQLite schema and SyncRepo"
```

---

### Task 2: `calma-sync` Foundation — Type Mapper, Identifier Guard & Schema Drift Engine (`FR-11`, `FR-13`)

**Files:**
- Modify: `calma/Cargo.toml` (add `crates/calma-sync` member & workspace dep)
- Create: `calma/crates/calma-sync/Cargo.toml`
- Create: `calma/crates/calma-sync/src/lib.rs`
- Create: `calma/crates/calma-sync/src/error.rs`
- Create: `calma/crates/calma-sync/src/types.rs`
- Create: `calma/crates/calma-sync/src/schema.rs`

**Interfaces:**
- Consumes: `calma-core` (`ApiError`, `ErrorCode`), `calma-store` (`SchemaPolicy`), `arrow::datatypes::DataType`.
- Produces:
  - `SyncError` enum (`Validation`, `UnsupportedColumns`, `SchemaDrift`, `Connection`, `Authentication`, `Upstream`, `Store`) with `From<SyncError> for ApiError`.
  - `PgSourceColumn { name, udt_name, format_type, precision, scale, nullable, has_default }`.
  - `MappedColumn { name, pg_type, arrow_type, clickhouse_type, nullable, is_unconstrained_numeric }`.
  - `map_pg_columns(columns: &[PgSourceColumn], exclude: &[String]) -> Result<Vec<MappedColumn>, SyncError>`.
  - `validate_identifier(name: &str, label: &str) -> Result<&str, SyncError>`, `quote_pg_ident`, `quote_ch_ident`.
  - `ColumnSnapshot` (`Serialize`/`Deserialize`) & `DriftReport` (`added_columns`, `removed_columns`, `type_changes`, `precision_narrowings`).
  - `evaluate_schema_drift(previous: Option<&[ColumnSnapshot]>, current: &[MappedColumn], policy: SchemaPolicy) -> DriftDecision` (`NoChange`, `AddColumns(Vec<MappedColumn>)`, `Pause(DriftReport)`).
  - `build_create_table_ddl(db: &str, table: &str, cols: &[MappedColumn], primary_key: &[String]) -> Result<String, SyncError>` (always emits `ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (...)` + system columns `_calma_version UInt64`, `_calma_is_deleted UInt8 DEFAULT 0`).
  - `build_add_column_ddls(db: &str, table: &str, added: &[MappedColumn]) -> Result<Vec<String>, SyncError>`.

- [ ] **Step 1: Scaffold `calma/crates/calma-sync` and write failing unit tests in `types.rs` and `schema.rs`**

Tests must assert:
1. Core PG types map accurately: `bool`→`Bool`/`Boolean`, `int2`→`Int16`, `int4`→`Int32`, `int8`→`Int64`, `float4`→`Float32`, `float8`→`Float64`, `numeric(10,2)`→`Decimal(10, 2)` (`Decimal128(10, 2)`), `numeric(50,4)`→`Decimal(50, 4)` (`Decimal256(50, 4)`), unconstrained `numeric`→`String` (`Utf8`, `is_unconstrained_numeric: true`), `text`/`varchar`/`uuid`/`json`/`jsonb`→`String`, `date`→`Date32`, `timestamp`/`timestamptz`→`DateTime64(6, 'UTC')`. Nullable PG columns wrap ClickHouse type in `Nullable(...)` unless part of `primary_key`.
2. Unsupported PG types (`_int4` array, `int4range`, `interval`, `bytea`, custom enum) fail with `SyncError::UnsupportedColumns` listing exact column names, AND succeed when those columns are listed in `exclude`.
3. `validate_identifier` rejects empty strings, `;`, quotes, spaces, backticks, or names > 128 chars (Review Focus #1).
4. `build_create_table_ddl` generates `ENGINE = ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (...)` with `_calma_version UInt64` and `_calma_is_deleted UInt8 DEFAULT 0`.
5. `evaluate_schema_drift`:
   - `auto_add_nullable` allows newly added nullable column (or `NOT NULL` with default) → `DriftDecision::AddColumns`.
   - `auto_add_nullable` halts on newly added `NOT NULL` without default, dropped column, type family change (`INT4 → TEXT`), or precision narrowing (`NUMERIC(12,2) → NUMERIC(8,2)`) → `DriftDecision::Pause(report)`.
   - `pause_and_warn` halts on ANY schema change including newly added nullable columns → `DriftDecision::Pause(report)`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-sync -j 1`
Expected: FAIL (`todo!()` / missing implementations)

- [ ] **Step 3: Implement `error.rs`, `types.rs`, `schema.rs`, and `lib.rs`**

Keep functions pure and deterministic; `ClickHouse` `ReplacingMergeTree` key columns MUST be non-nullable in the DDL (reject nullable PK column with `Validation` error).

- [ ] **Step 4: Run tests and clippy**

Run: `cd calma && cargo clippy -p calma-sync --all-targets -j 1 -- -D warnings && cargo test -p calma-sync -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/Cargo.toml calma/crates/calma-sync
git commit -m "feat(calma): M3 task 2 — calma-sync PG/Arrow/ClickHouse type mapper and schema drift engine"
```

---

### Task 3: ClickHouse Writer & Staging/Exchange Lifecycle (`FR-11`, `FR-12`, `EC-14`)

**Files:**
- Create: `calma/crates/calma-sync/src/clickhouse_writer.rs`
- Modify: `calma/crates/calma-sync/src/lib.rs`

**Interfaces:**
- Consumes: `calma_connector::{ensure_host_allowed, sanitize_error_with_secret}`, `calma_core::{HostAllowlist, SecretString}`, `calma_store::ConnectorRecord`, `arrow::record_batch::RecordBatch`, `arrow::ipc::writer::StreamWriter`, `schema::{build_create_table_ddl, build_add_column_ddls, quote_ch_ident, validate_identifier}`.
- Produces:
  - `ClickHouseWriter`:
    - `pub fn new(connector: &ConnectorRecord, secret: SecretString, allowlist: Option<&HostAllowlist>) -> Result<Self, SyncError>`
    - `pub async fn database_engine(&self, database: &str) -> Result<String, SyncError>` (queries `system.databases`; used by API & executor for `EC-14`)
    - `pub async fn ensure_atomic_database(&self, database: &str) -> Result<(), SyncError>` (returns `SyncError::Validation` if engine != `"Atomic"`)
    - `pub async fn table_exists(&self, database: &str, table: &str) -> Result<bool, SyncError>`
    - `pub async fn create_table_if_not_exists(&self, database: &str, table: &str, cols: &[MappedColumn], pk: &[String]) -> Result<(), SyncError>`
    - `pub async fn apply_add_columns(&self, database: &str, table: &str, added: &[MappedColumn]) -> Result<(), SyncError>`
    - `pub async fn insert_arrow_batch(&self, database: &str, table: &str, batch: &RecordBatch) -> Result<u64, SyncError>` (serializes `RecordBatch` to Arrow IPC stream, POSTs `INSERT INTO <db>.<table> FORMAT ArrowStream`, returns serialized byte count)
    - `pub async fn swap_staging_table(&self, database: &str, target_table: &str, staging_table: &str) -> Result<(), SyncError>` (checks `table_exists`: if exists → `EXCHANGE TABLES <db>.<target> AND <db>.<staging>` then `DROP TABLE IF EXISTS <db>.<staging>`; if not exists → `RENAME TABLE <db>.<staging> TO <db>.<target>`)
    - `pub async fn drop_table_if_exists(&self, database: &str, table: &str) -> Result<(), SyncError>` (staging cleanup on failure, Review Focus #2)

- [ ] **Step 1: Write failing unit tests in `clickhouse_writer.rs`**

Cover:
1. `encode_arrow_stream(batch)` round-trips an Arrow `RecordBatch` containing source columns + `_calma_version (UInt64)` + `_calma_is_deleted (UInt8)` via `arrow::ipc::reader::StreamReader` with identical schema and values.
2. `build_insert_query(db, table)` quotes identifiers safely and rejects injection characters.
3. `staging_table_name(target, run_seq)` produces `<target>__calma_staging_<run_seq>` and validates identifiers.
4. Error responses sanitize embedded secrets and never put credentials in URL query strings (`NFR-1`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-sync clickhouse_writer -j 1`
Expected: FAIL

- [ ] **Step 3: Implement `clickhouse_writer.rs`**

Use `reqwest::Client::builder().redirect(Policy::none())`, credentials exclusively in `X-ClickHouse-User` / `X-ClickHouse-Key`, connect-time `ensure_host_allowed` before every HTTP call, and `arrow::ipc::writer::StreamWriter` to encode each `RecordBatch` on the fly without accumulating batches.

- [ ] **Step 4: Run tests and clippy**

Run: `cd calma && cargo clippy -p calma-sync --all-targets -j 1 -- -D warnings && cargo test -p calma-sync -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-sync
git commit -m "feat(calma): M3 task 3 — ClickHouse ArrowStream writer and staging/exchange swap"
```

---

### Task 4: PostgreSQL Streaming Reader & Sync Executor (`FR-11`, `FR-12`, `FR-13`, `NFR-3`, `EC-6`)

**Files:**
- Modify: `calma/crates/calma-connector/src/postgres.rs` (make `build_connect_options` / `validate_host` `pub` for reuse by `calma-sync`)
- Create: `calma/crates/calma-sync/src/pg_reader.rs`
- Create: `calma/crates/calma-sync/src/executor.rs`
- Modify: `calma/crates/calma-sync/src/lib.rs`

**Interfaces:**
- Consumes: `calma_connector::postgres::build_connect_options`, `ensure_host_allowed`, `decrypt_secret`, `sanitize_error_with_secret`, `SyncRepo`, `ConnectorRepo`, `types`, `schema`, `clickhouse_writer`.
- Produces:
  - `introspect_pg_table(connector, secret, allowlist, schema, table) -> Result<Vec<PgSourceColumn>, SyncError>` (also used by API pipeline validation!).
  - `build_incremental_window_sql(...)` (pure, unit-tested SQL builder for `timestamp`, `int64`, `text` cursors with `cursorLookback` and `cursorSafetyLag`, plus `COUNT(*)` query for `rows_skipped_null_cursor`).
  - `SyncExecutor::new(store, cipher, allowlist)` + `SyncExecutor::execute_run(&self, run: &SyncRun) -> Result<(), SyncError>` (handles entire run lifecycle and always records final status via `store.complete_sync_run`).

- [ ] **Step 1: Write failing unit tests in `pg_reader.rs`**

Cover:
1. `build_incremental_window_sql` for initial run (`last_cursor = None`), subsequent `timestamp` run with `lookback = 300s` and `safety_lag = 10s`, `int64` run with `lookback = 5`, and `text` run — verifying `WHERE <cursor> IS NOT NULL`, deterministic `ORDER BY (<cursor>, <pk...>)`, and safe identifier quoting.
2. `PgBatchBuilder` converts decoded PG values (including `NULL`s, `NUMERIC(10,2)` → `Decimal128`, `NUMERIC(50,4)` → `Decimal256`, unconstrained `NUMERIC` → `Utf8`, `TIMESTAMPTZ` → `TimestampMicrosecond(Some("UTC"))`, `DATE` → `Date32`, `BOOL`, `INT2/4/8`, `FLOAT4/8`, `UUID`, `JSONB`) into an Arrow `RecordBatch` appended with `_calma_version = run_seq` and `_calma_is_deleted = 0`, and extracts canonical `max_cursor` string.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-sync pg_reader -j 1`
Expected: FAIL

- [ ] **Step 3: Implement `pg_reader.rs` and `executor.rs`**

Key streaming & correctness rules:
- **Zero full-table buffering (`NFR-3`)**: fetch PG rows via `sqlx::query(...).fetch(&mut *tx)` stream; push each row directly into typed Arrow `ArrayBuilder`s; whenever `builder.len() >= batch_size`, `finish()` into a single `RecordBatch`, flush to ClickHouse via `writer.insert_arrow_batch(...)`, drop the `RecordBatch`, and reset fresh builders. Peak memory stays `O(batch_size)`.
- **`full_snapshot`**: `BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY`; verify ClickHouse database is `Atomic`; create staging table `<target>__calma_staging_<run_seq>`; stream all batches; call `swap_staging_table`; on ANY error call `drop_table_if_exists(staging)` before failing (Review Focus #2).
- **`incremental`**: `BEGIN TRANSACTION READ ONLY`; query `COUNT(*)` where `cursor IS NULL` → `rows_skipped_null_cursor`; stream rows in cursor window; ensure target table exists; write batches; advance `last_cursor_value` ONLY if `rows_written > 0` and `max_cursor.is_some()` (`EC-6` preserves `last_cursor_value` when 0 rows).
- **Schema drift (`AC-9`)**: before writing any rows, compare `introspect_pg_table` result against `pipeline.target_schema_snapshot_json` using `evaluate_schema_drift`. On `DriftDecision::Pause(report)`, call `complete_sync_run` with `SyncRunStatus::PausedSchemaDrift` and serialized JSON `report` in `error_summary` without touching ClickHouse or `last_cursor_value`. On `DriftDecision::AddColumns(added)`, execute `writer.apply_add_columns` before streaming.

- [ ] **Step 4: Run tests and clippy**

Run: `cd calma && cargo clippy -p calma-connector -p calma-sync --all-targets -j 1 -- -D warnings && cargo test -p calma-sync -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-connector/src/postgres.rs calma/crates/calma-sync
git commit -m "feat(calma): M3 task 4 — streaming PostgreSQL Arrow reader and sync run executor"
```

---

### Task 5: Worker Lease Loop, Heartbeat, Crash Recovery & CLI Wiring (`FR-19`, `NFR-11`)

**Files:**
- Create: `calma/crates/calma-sync/src/worker.rs`
- Modify: `calma/crates/calma-sync/src/lib.rs`
- Modify: `calma/crates/calma-cli/Cargo.toml`
- Modify: `calma/crates/calma-cli/src/server.rs`

**Interfaces:**
- Consumes: `SyncRepo`, `SyncExecutor`, `AppConfig`, `SecretCipher`, `tokio::sync::watch` shutdown channel.
- Produces:
  - `WorkerConfig { worker_id, poll_interval, heartbeat_interval, stale_threshold }` (default: `poll = 1s`, `heartbeat = 10s`, `stale = 30s` = `3 × heartbeat`).
  - `SyncWorker::new(store, cipher, allowlist, config)`
  - `SyncWorker::run(self, shutdown: tokio::sync::watch::Receiver<bool>) -> Result<(), SyncError>`
  - `calma serve --role worker` runs `SyncWorker` (no HTTP port bound); `--role all` runs HTTP + `SyncWorker` concurrently and drains both on `SIGTERM`/`SIGINT` within `shutdown_timeout_secs`.

- [ ] **Step 1: Write failing unit/integration tests in `worker.rs`**

Cover:
1. On startup, `SyncWorker` immediately calls `reap_stale_runs` and marks a pre-seeded stale `running` row as `failed` with `error_summary = "WORKER_LOST"`, allowing a new run to be enqueued (`AC-14` lease recovery).
2. Heartbeat loop refreshes `heartbeat_at` periodically while a run is active and stops cleanly when the run finishes.
3. Sending shutdown signal stops polling and exits `SyncWorker::run` promptly with `Ok(())`.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-sync worker -j 1`
Expected: FAIL

- [ ] **Step 3: Implement `worker.rs` and wire into `calma/crates/calma-cli/src/server.rs`**

In `server.rs`:
- `Role::Worker`: instantiate `SecretCipher`, `SyncWorker`, watch channel; await `shutdown.wait()`, signal worker shutdown, drain up to `config.shutdown_timeout_secs`, close `store`.
- `Role::All`: spawn `SyncWorker::run(worker_shutdown_rx)` alongside HTTP server; on `SIGTERM`/`SIGINT` trigger BOTH HTTP drain AND `worker_shutdown_tx.send(true)`, await both within `config.shutdown_timeout_secs`, then close `store`.
- `Role::Api`: HTTP only (no worker spawned).

- [ ] **Step 4: Run tests and clippy**

Run: `cd calma && cargo clippy -p calma-sync -p calma-cli --all-targets -j 1 -- -D warnings && cargo test -p calma-sync -p calma-cli -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-sync calma/crates/calma-cli
git commit -m "feat(calma): M3 task 5 — SyncWorker lease/heartbeat recovery and CLI worker wiring"
```

---

### Task 6: Sync Pipeline HTTP API & Connector Delete Protection (`FR-6`, `FR-11`, `FR-12`, `EC-14`)

**Files:**
- Modify: `calma/crates/calma-api/Cargo.toml` (add `calma-sync`)
- Create: `calma/crates/calma-api/src/routes/sync_pipelines.rs`
- Modify: `calma/crates/calma-api/src/routes/mod.rs`
- Modify: `calma/crates/calma-api/src/routes/rbac_stubs.rs` (remove `sync_pipelines` stub)
- Modify: `calma/crates/calma-api/src/routes/connectors.rs` (`delete_connector` 409 check on referencing pipelines)
- Modify: `calma/crates/calma-api/tests/m1_api_tests.rs` (remove `/api/v1/sync-pipelines` from 501 stub assertion; keep 403 viewer RBAC test!)
- Create: `calma/crates/calma-api/tests/m3_api_tests.rs`

**Interfaces:**
- Consumes: `SyncRepo`, `ConnectorRepo`, `calma_sync::{validate_identifier, map_pg_columns, introspect_pg_table, ClickHouseWriter}`, `AuthUser`, `require_role`, `insert_audit`.
- Produces HTTP routes (all `admin | editor` via `guard_writer`, `403` for `viewer`, `401` for anonymous):
  - `GET /api/v1/sync-pipelines`
  - `POST /api/v1/sync-pipelines` (`201 Created`)
  - `GET /api/v1/sync-pipelines/:id` (includes `deletesPropagated: bool` — `false` for `incremental`, `true` for `full_snapshot` — plus column preview/warnings)
  - `PATCH /api/v1/sync-pipelines/:id` (`409 SYNC_ALREADY_RUNNING` if active)
  - `DELETE /api/v1/sync-pipelines/:id` (`204 No Content`, or `409 SYNC_ALREADY_RUNNING` if active)
  - `POST /api/v1/sync-pipelines/:id/run` (`202 Accepted` with `SyncRunDto`; `409 SYNC_ALREADY_RUNNING` if active; optional `?wait=true` polling `get_sync_run` up to 30s until terminal state)
  - `GET /api/v1/sync-pipelines/:id/runs`

- [ ] **Step 1: Write failing API tests in `calma/crates/calma-api/tests/m3_api_tests.rs`**

Cover (no Docker required for pure API validation & queue semantics):
1. RBAC: anonymous → `401`, `viewer` → `403` on all `/api/v1/sync-pipelines*` routes; `editor`/`admin` allowed.
2. Validation: rejects non-postgres source, non-clickhouse target, empty `primaryKey`, `incremental` without `cursorColumn`/`cursorType`, invalid SQL identifiers (Review Focus #1), invalid `batchSize` (`<= 0`).
3. Default `cursorLookbackSeconds = 300` applied for `timestamp` cursor and `0` for `int64`/`text`; `GET /api/v1/sync-pipelines/:id` returns `deletesPropagated: false` for `incremental` and `true` for `full_snapshot`.
4. `POST /api/v1/sync-pipelines/:id/run` returns `202 Accepted` (`status: "queued"`, `runSeq: 1`); immediate second call returns `409 SYNC_ALREADY_RUNNING`; `PATCH`/`DELETE` while queued returns `409 SYNC_ALREADY_RUNNING`.
5. `DELETE /api/v1/connectors/:id` while referenced by a sync pipeline returns `409 Conflict` listing the blocking pipeline ID in `error.details` (Review Focus #5).
6. Pipeline create/update/delete/run mutations emit `audit_events` rows (`FR-6`).

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-api --test m3_api_tests -j 1`
Expected: FAIL

- [ ] **Step 3: Implement `sync_pipelines.rs`, update `mod.rs`, `rbac_stubs.rs`, `connectors.rs`, and `m1_api_tests.rs`**

Validation notes:
- On `POST /api/v1/sync-pipelines`, if source connector has discovered columns in `data_source_tables` (or is reachable), validate unsupported PG types via `map_pg_columns` unless excluded; if target connector is `connected`, verify `Atomic` database engine for `full_snapshot` (`EC-14`) — and enforce both checks again at run execution time in `SyncExecutor` so they can never be bypassed!

- [ ] **Step 4: Run workspace API tests and clippy**

Run: `cd calma && cargo clippy -p calma-api --all-targets -j 1 -- -D warnings && cargo test -p calma-api -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-api
git commit -m "feat(calma): M3 task 6 — sync-pipelines HTTP API and connector delete 409 guard"
```

---

### Task 7: Real-Container AC Tests (`AC-8`, `AC-9`, `AC-14`, `EC-6`, `EC-14`, `NFR-3`) & CI Wiring

**Files:**
- Create: `calma/crates/calma-sync/tests/m3_sync_tests.rs`
- Modify: `.github/workflows/ci.yml` (add `m3_sync_tests` to `container-tests` job)

**Interfaces:**
- Consumes: `testcontainers` / `testcontainers-modules` (`postgres:16-alpine`, `clickhouse/clickhouse-server:24.8`), `SqliteStore`, `SyncRepo`, `SyncExecutor`, `SyncWorker`, `ClickHouseWriter`, `SecretCipher`.
- Produces: real-container integration tests (zero mocks, `#[ignore]` locally so `cargo test --workspace` works without Docker, run live in CI `container-tests`):
  - `ac_8_ec_6_ec_14_real_pg16_to_ch24_8_incremental_full_snapshot_empty_and_non_atomic`
  - `ac_9_real_pg16_to_ch24_8_schema_drift_pause_and_auto_add`
  - `ac_14_real_late_commit_lookback_and_worker_crash_recovery`
  - `nfr_3_million_row_streaming_sync_rss_bound` (samples `/proc/self/status` `VmRSS` before & during 1,000,000-row sync, asserts delta `<= 512 MiB`, prints measured RSS for M3 sign-off ledger)

- [ ] **Step 1: Write `calma/crates/calma-sync/tests/m3_sync_tests.rs`**

Pin containers verbatim to `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8` (with `CLICKHOUSE_USER`, `CLICKHOUSE_PASSWORD`, `CLICKHOUSE_DEFAULT_ACCESS_MANAGEMENT=1`, matching `calma/ci/versions.toml` and `m2_connector_tests.rs`). Assert:
1. **AC-8**: Seed 25,000 PG rows (`id`, `amount NUMERIC(10,2)`, `updated_at TIMESTAMPTZ`, plus 3 `NULL` `updated_at` rows to verify `rows_skipped_null_cursor == 3`). Run incremental sync → `status == "success"`, `rows_read == 25000`, `rows_written == 25000`, `SELECT count() FROM raw_orders FINAL == 25000`. Insert 500 new rows (including 10 sharing the exact max `updated_at` boundary) → re-run → `SELECT count() FROM raw_orders FINAL == 25500`. Run `full_snapshot` → verify staging table is gone and `FINAL` count equals 25,503 (all rows including null-cursor ones).
2. **EC-6**: Empty PG table (0 rows) syncs cleanly (`rows_read == 0`, `rows_written == 0`) without resetting an existing `last_cursor_value`.
3. **EC-14**: Create a ClickHouse database with `ENGINE = Memory` (non-`Atomic`) → `ensure_atomic_database` rejects `full_snapshot` with `VALIDATION_ERROR`.
4. **AC-9**: Under `pause_and_warn`, alter PG column (`INT → TEXT`) and drop a column → next run ends in `paused_schema_drift`, target row count & `last_cursor_value` unchanged, `error_summary` names the drifted columns. Under `auto_add_nullable`, add a new nullable `notes TEXT` column in PG → next run auto-adds `notes Nullable(String)` in ClickHouse and succeeds.
5. **AC-14**: Advance incremental cursor to `T`, insert a late-committed row with `updated_at = T - 2 minutes` (within 5-min lookback) → next run syncs the late row with `FINAL` count `+1` and 0 duplicates. Simulate crashed worker (`running` row with expired `heartbeat_at`) → start `SyncWorker` → row marked `failed` with `error_summary == "WORKER_LOST"`, `last_cursor_value` unchanged, new enqueue succeeds with `run_seq + 1`.
6. **NFR-3**: Generate 1,000,000 rows in PG via `INSERT INTO big_orders SELECT g, ... FROM generate_series(1, 1000000) g`, sample `/proc/self/status` `VmRSS` before and periodically during streaming sync (batch size 10,000), assert `rows_written == 1_000_000` and peak `VmRSS` delta `<= 512 MiB`.

- [ ] **Step 2: Verify compilation & clippy locally (and update `.github/workflows/ci.yml`)**

Add `cargo test -p calma-sync --test m3_sync_tests -- --ignored --nocapture` to `container-tests` in `.github/workflows/ci.yml` (excluding the 1M-row benchmark or running it explicitly so CI stays fast and bounded, while running the 1M-row `nfr_3` test in CI to record real `VmRSS`!).

Run: `cd calma && cargo fmt --check && cargo clippy -p calma-sync --all-targets -j 1 -- -D warnings && cargo test -p calma-sync --test m3_sync_tests --no-run -j 1`
Expected: PASS (compiles cleanly with 0 warnings)

- [ ] **Step 3: Commit**

```bash
git add calma/crates/calma-sync/tests/m3_sync_tests.rs .github/workflows/ci.yml
git commit -m "test(calma): M3 task 7 — real-container AC-8/AC-9/AC-14/EC-6/EC-14/NFR-3 tests and CI wiring"
```

---

### Task 8: SPA Sync Pipelines UI, Playwright E2E Expansion & Operator Docs (`FR-11`, `NFR-8`)

**Files:**
- Modify: `calma/web/src/api.ts`
- Create: `calma/web/src/SyncPipelinesPanel.tsx`
- Modify: `calma/web/src/App.tsx`
- Modify: `calma/web/e2e/calma-m1-m2.spec.ts`
- Modify: `calma/README.md`

**Interfaces:**
- Consumes: `/api/v1/sync-pipelines*` endpoints and `ConnectorDto[]` already loaded in `App.tsx`.
- Produces:
  - Typed client functions in `api.ts`: `listSyncPipelines`, `createSyncPipeline`, `getSyncPipeline`, `deleteSyncPipeline`, `triggerSyncRun`, `listSyncRuns`.
  - `SyncPipelinesPanel` tab in `App.tsx` (visible to `admin` & `editor`, hidden from `viewer`):
    - Form to create a PostgreSQL → ClickHouse pipeline (source PG connector/schema/table, target CH connector/database/table, `primaryKey`, `mode` selector with explicit notice for `incremental` that hard deletes in source are not propagated until `full_snapshot` or CDC per `FR-11`, `cursorColumn`/`cursorType`/`cursorLookbackSeconds`, `schemaPolicy`, `excludeColumns`).
    - Pipeline list with **Run now** button, **Delete** button, `deletesPropagated` indicator, `lastCursorValue`, and expandable run history table (`runSeq`, `status`, `rowsRead`/`rowsWritten`, `rowsSkippedNullCursor`, `errorSummary`).

- [ ] **Step 1: Add typed API client functions to `calma/web/src/api.ts` and implement `SyncPipelinesPanel.tsx` + `App.tsx` tab**

- [ ] **Step 2: Extend Playwright E2E QA suite (`calma/web/e2e/calma-m1-m2.spec.ts`)**

Add test assertions verifying:
- `Sync Pipelines` tab is visible to `admin`/`editor`, renders cleanly at `1280×720` with zero horizontal overflow and zero console/page errors.
- Incremental mode displays the explicit `FR-11` hard-delete limitation notice.
- Submitting invalid pipeline input surfaces the structured error alert cleanly.

- [ ] **Step 3: Update `calma/README.md` for M3 sync engine, worker lease recovery, and `NFR-3` memory bound**

- [ ] **Step 4: Run full local verification suite**

Run:
1. `cd calma/web && npx tsc --noEmit && npm run build`
2. `cd calma && cargo fmt --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test --workspace -j 1 && cargo audit`
3. `cd calma/web && npm run test:e2e`
4. `python3 scripts/spec_validator.py --file docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md --strict`

Expected: ALL PASS (0 warnings, 0 errors, 100/100 spec score)

- [ ] **Step 5: Commit, push, verify all 5 CI jobs (including real-container M3 tests & NFR-3 RSS), and write M3 exit-gate ledger in `.superpowers/sdd/`**

---

## Self-Review Checklist (verified against Spec 01)

1. **Spec coverage**:
   - `FR-11` (pipeline CRUD, PK/cursor rules, `ReplacingMergeTree(_calma_version, _calma_is_deleted)`, unsupported column rejection + `excludeColumns`, incremental hard-delete limitation notice) → Tasks 1, 2, 3, 6, 8. *(Note: Dataset editor warning when reading `ReplacingMergeTree` without `FINAL` belongs to the Dataset editor in M4.)*
   - `FR-12` (`202 Accepted`, `?wait=true`, `409` active conflict, bounded Arrow streaming, `cursorLookback`, `cursorSafetyLag`, `rows_skipped_null_cursor`, `REPEATABLE READ` + staging + `EXCHANGE TABLES`, `Atomic` check, cursor commit after target ack) → Tasks 1, 3, 4, 6, 7.
   - `FR-13` (PG→Arrow→CH core type mapping, `NUMERIC(p,s)` vs unconstrained `NUMERIC → String` preview, `auto_add_nullable` vs `pause_and_warn` → `paused_schema_drift`) → Tasks 2, 4, 6, 7.
   - `FR-19` (worker lease `worker_id` + `heartbeat_at <= 10s`, `3×` stale detection → `failed` + `WORKER_LOST`, atomic conditional `UPDATE ... WHERE status = 'queued'`) → Tasks 1, 5, 7.
   - `FR-6` connector delete `409 Conflict` listing blocking sync pipeline IDs → Task 6.
   - `EC-6`, `EC-10`, `EC-14`, `NFR-3`, `NFR-9`, `NFR-10` → Tasks 1, 3, 4, 7.
2. **Type consistency**: `SyncRepo`, `SyncPipeline`, `SyncRun`, `SyncRunCompletion`, `MappedColumn`, `DriftDecision`, `ClickHouseWriter`, `SyncExecutor`, `SyncWorker` names and signatures match across Tasks 1–8.
3. **Review Focus**: All 5 high-risk failure modes are explicitly pinned to tests in Tasks 1, 2, 3, 4, 6, and 7.
