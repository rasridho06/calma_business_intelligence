# Calma Spec 01 — Milestone M2 (Connectors & Query Plane) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the Milestone M2 vertical: **real** connector engines (PostgreSQL via `sqlx`, ClickHouse via HTTP(S) `ArrowStream`, local CSV/Parquet via Apache DataFusion), schema discovery persisted in `data_source_tables`, streaming file ingestion with Parquet materialization, and a **guarded read-only SQL query plane** that fails closed on anything it cannot prove to be read-only.

**Architecture:** A new crate `calma-connector` owns every outbound data-plane driver (PostgreSQL, ClickHouse, local file) and the pure `sqlguard` module. `calma-api` stays the HTTP surface only (its crate doc says exactly that: `calma/crates/calma-api/src/lib.rs:4-7`): it authenticates, authorizes, resolves the caps and maps engine errors onto the single error envelope. `calma-store` keeps the metadata (connectors, discovered tables, audit events). The metadata store stays SQLite WAL; the *data* lives in the user's own PostgreSQL/ClickHouse, never in Calma's own database.

**Tech Stack:** Rust stable (2021 edition), `axum` (+ `multipart`), `tokio`, `sqlx` (`sqlite` **+ `postgres`**, `runtime-tokio`, `migrate`), `arrow`/`parquet`/`datafusion` (local files), `sqlparser` (SQL AST guard), `reqwest` (`rustls-tls`) for ClickHouse HTTP, `testcontainers` (real containers in AC tests), Vite + React 19 + TypeScript (SPA).

**Spec:**
- Approved Spec (EN): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`
- Approved Spec (ID): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.id.md`
- M1 plan (patterns to mirror): `docs/superpowers/plans/2026-12-20-calma-spec-01-m1-runtime-security-core.md`
- M2 exit gate: **AC-5, AC-6, AC-7, AC-13** (`docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md:139-198`)

## Environment Prerequisites (verified 2026-12-21)

| Item | State | Evidence |
|---|---|---|
| Rust toolchain | `rustc 1.100.1`, `cargo 1.100.1` | `rustc --version` (2026-12-21) |
| Node / npm | `node v24.3.0`, `npm 11.4.2` | M1 plan, Environment Prerequisites |
| Docker Engine | **required for Task 7** (`testcontainers`); GitHub `ubuntu-latest` runners ship Docker | M1 plan:22 states Docker is not required for M1 and is required before M2 |
| `datafusion` | `56.0.0`, Apache-2.0, `rust-version = 1.95.0` (≤ 1.100.1 ✓) | `cargo info datafusion` (2026-12-21) |
| `sqlparser` | `0.64.0` | `cargo search sqlparser` (2026-12-21) |
| `arrow` / `parquet` | `60.2.0` | `cargo search arrow`, `cargo search parquet` (2026-12-21) |
| `testcontainers` / `testcontainers-modules` | `0.29.2` / `0.16.0` | `cargo search testcontainers` (2026-12-21) |
| Pinned images | `postgres:16-alpine`, `clickhouse/clickhouse-server:24.8` | `calma/ci/versions.toml` |

**Dependency-version rule:** `datafusion 56` and `arrow/parquet 60` are *different* Arrow generations. The workspace must use **one** Arrow generation for the whole data plane (DataFusion re-exports its own Arrow types). Implementation Task 1 therefore pins `arrow`/`parquet` to the exact versions `datafusion 56` depends on (read from `cargo info datafusion` / the lockfile) instead of taking the newest `60.2.0`.

## Global Constraints

- **Zero simulation** (`NFR-9`): every AC test runs against the **real** PostgreSQL 16 and ClickHouse 24.8 containers. Mocked database clients are forbidden in AC tests; the SQL guard may use pure fixtures (it is pure logic).
- **Secrets** (`NFR-1`): the connector password is decrypted only inside the engine, is bound as AEAD associated data to the connector id (`FR-3`), and MUST NOT appear in a response body, a log line, an `audit_events` row, an engine error message, or a DSN.
- **SSRF** (`FR-6`): the host allowlist is checked **again at connect time**, after DNS resolution, for every resolved address — not only at connector-create time. A host that resolves to a forbidden address is rejected **before a socket is opened** (`EC-13`).
- **Query caps** (`NFR-4`): hard server ceilings `timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520` (20 MiB). A client value above a ceiling is **clamped**, never honoured.
- **Fail closed** (`FR-10a`): SQL that the guard cannot parse, cannot classify as read-only, or references an unknown table is rejected with `QUERY_NOT_READ_ONLY` / `403` **before** it reaches a database.
- **Read-only at the database** (`FR-10a.3`): PostgreSQL runs in `BEGIN READ ONLY` with `statement_timeout`; ClickHouse runs with `readonly=2`, `max_execution_time`, `max_result_rows`, `max_result_bytes`.
- **Audit** (`FR-6`): every connector mutation (create, update, delete, test, upload) is recorded in `audit_events` — outside the workspace VCS commits.
- **UI**: English copy, clean rendering at `>= 1280x720` (`NFR-8`), no Node.js runtime dependency in the release binary (`NFR-5`).

## Review Focus

1. **Fail-closed SQL guard** (`FR-10a.1`, `AC-13`): a statement that does not parse in the connector's dialect, a multi-statement string, and `EXPLAIN ANALYZE` MUST be rejected with `400 QUERY_NOT_READ_ONLY` — and **nothing** may be forwarded to the database. The guard must also run on SQL Calma composes itself (metric expressions), not only on user input.
2. **Secret leakage through error messages** (`NFR-1`): a driver error (`connection failed: postgres://user:secret@host/db`) MUST be sanitized before it is stored in `connectors.last_error` or returned to the client. The sanitizer is a unit-tested pure function; it must not remove the useful part of the message.
3. **Upload path safety** (`FR-8`, `EC-4`): the client-supplied file name MUST NOT influence the stored path (server-generated UUID + extension), the byte cap MUST abort the **stream** (no full buffering) and delete the partial file, and a malformed file MUST return `400` with line-level details.
4. **Caps are enforced while streaming** (`NFR-4`, `EC-5`): `max_bytes` and `max_rows` are checked **as the rows arrive**; on breach the execution is cancelled, the connection is released, and the answer is `413 BYTE_LIMIT_EXCEEDED` / `408 QUERY_TIMEOUT` — not "read everything, then complain".
5. **SSRF at connect time** (`FR-6`, `EC-13`): the allowlist check happens inside the engine, immediately before the connection is opened, for **every** resolved address (IPv4 + IPv6). A connector created in dev (no allowlist) must not become a scanner once the allowlist is set.

## File Map

```text
calma/Cargo.toml                                        # Task 1: M2 workspace deps (one Arrow generation)
calma/crates/calma-core/src/config.rs                   # Task 1: query caps + upload cap (clamped)
calma/crates/calma-store/migrations/0002_m2_connectors.sql  # Task 1: indexes for data_source_tables
calma/crates/calma-store/src/{traits.rs,sqlite.rs,models.rs} # Task 1: table discovery repo
calma/crates/calma-connector/                           # Task 2: new crate — engines + sqlguard
  Cargo.toml
  src/lib.rs                                            # Task 2: ConnectorEngine trait + registry
  src/error.rs                                          # Task 2: engine error → envelope mapping
  src/redact.rs                                         # Task 2: DSN/secret sanitizer (unit-tested)
  src/postgres.rs                                       # Task 3: PostgreSQL driver
  src/clickhouse.rs                                     # Task 4: ClickHouse driver
  src/local_file.rs                                     # Task 5: DataFusion driver + upload ingestion
  src/sqlguard.rs                                       # Task 6: sqlparser guard (pure)
calma/crates/calma-api/src/routes/{connectors.rs,query.rs}  # Task 5/6: upload, test, toggle, query
calma/crates/calma-api/src/lib.rs                       # Task 6: route wiring
calma/crates/calma-api/tests/m2_api_tests.rs             # Task 6: API-level (no container)
calma/crates/calma-connector/tests/m2_connector_tests.rs # Task 7: real-container AC-5/AC-7/AC-13
calma/web/src/{api.ts,App.tsx}                          # Task 8: connectors + query console UI
.github/workflows/ci.yml                                # Task 9: container job + strict spec gate
scripts/spec_validator.py                               # Task 9: vendored validator (CI currently degrades)
calma/README.md                                         # Task 9: operator docs for the query plane
```

---

### Task 1: Workspace Dependencies, Config Caps & Store Extension

**Files:**
- Modify: `calma/Cargo.toml` (workspace deps)
- Modify: `calma/crates/calma-core/src/config.rs` (caps)
- Modify: `calma/crates/calma-store/src/{traits.rs,sqlite.rs}` (table discovery repo)
- Create: `calma/crates/calma-store/migrations/0002_m2_connectors.sql`

**Interfaces:**
- Consumes: the M1 `AppConfig` (`calma/crates/calma-core/src/config.rs:114`) and `ConnectorRepo` (`calma/crates/calma-store/src/traits.rs:66`).
- Produces: `AppConfig { query_caps: QueryCaps, max_upload_bytes: u64 }`; `ConnectorRepo::replace_discovered_tables`, `list_discovered_tables`, `set_table_queryable`, `delete_discovered_tables`.

- [ ] **Step 1: Pin the M2 dependencies in the workspace**
  Add to `[workspace.dependencies]`: `sqlx` gains the `postgres` feature; `axum` gains `multipart`; `arrow`, `parquet`, `datafusion` (feature `parquet`), `sqlparser` (features `postgres`, `clickhouse` — the dialect feature names must be read from `cargo info sqlparser` before pinning), `testcontainers` + `testcontainers-modules` as **dev-dependencies** only.
  Pin `arrow`/`parquet` to the exact versions `datafusion 56` depends on (one Arrow generation for the whole workspace).

- [ ] **Step 2: Add the caps to the configuration**
  `QueryCaps { timeout_ms, max_rows, max_bytes }` with the ceilings of `NFR-4` as **constants** and the values read from `CALMA_QUERY_TIMEOUT_MS`, `CALMA_QUERY_MAX_ROWS`, `CALMA_QUERY_MAX_BYTES`, clamped to the ceilings. `CALMA_MAX_UPLOAD_BYTES` (default 200 MB, `FR-8`). Add unit tests: a client value above a ceiling is clamped; a malformed value falls back to the default.

- [ ] **Step 3: Extend the store with the discovered-table repository**
  Migration `0002_m2_connectors.sql`: index on `data_source_tables(connector_id)` (the `UNIQUE(connector_id, schema_name, name)` constraint already exists in `0001_m1_core.sql:83`). Repository methods: replace the discovered tables of a connector in one transaction, list them ordered by schema/name, toggle `is_queryable`, delete them with the connector (the `ON DELETE CASCADE` already exists, `0001_m1_core.sql:74`).
  Also add the optional `limit`/`offset` to `GET /api/v1/users` (deferred review finding #4: unbounded `list_users`) with a hard ceiling — the response stays a JSON array, so the API contract is unchanged.

- [ ] **Step 4: Verify**
  `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` (M1's 54 tests must stay green).

---

### Task 2: The `calma-connector` Crate — Engine Trait, Secret Handling, Redaction

**Files:**
- Create: `calma/crates/calma-connector/{Cargo.toml,src/lib.rs,src/error.rs,src/redact.rs}`

**Interfaces:**
- Consumes: `calma_core::{SecretCipher, ApiError}`, `calma_store::ConnectorRecord`, `calma_core::config::HostAllowlist`.
- Produces:
  ```rust
  pub trait ConnectorEngine: Send + Sync {
      async fn discover(&self, ctx: &EngineContext<'_>) -> Result<Vec<DiscoveredTable>, EngineError>;
      async fn execute(&self, ctx: &EngineContext<'_>, sql: &str, caps: &QueryCaps) -> Result<QueryOutcome, EngineError>;
  }
  pub struct EngineContext<'a> { pub connector: &'a ConnectorRecord, pub secret: SecretString, pub allowlist: Option<&'a HostAllowlist> }
  pub struct DiscoveredTable { pub schema_name: String, pub name: String, pub table_type: String, pub row_count: Option<i64>, pub columns: Vec<DiscoveredColumn> }
  pub struct QueryOutcome { pub columns: Vec<(String, String)>, pub rows: Vec<Vec<serde_json::Value>>, pub row_count: usize, pub truncated: bool, pub elapsed_ms: u64 }
  ```

- [ ] **Step 1: The engine trait and the registry**
  One engine per connector type (`postgres`, `clickhouse`, `local_file`), selected by `ConnectorRecord.connector_type`. The engine receives the **decrypted** secret, never the ciphertext.

- [ ] **Step 2: Decrypt with the connector id as AAD**
  Decrypt through `calma_core::SecretCipher` with the connector id bound as associated data (`FR-3`); a decryption failure maps to `SECRET_DECRYPTION_FAILED` (`500`, `EC-2`).

- [ ] **Step 3: The DSN/secret sanitizer** (`redact.rs`)
  Pure function `sanitize_error(text: &str) -> String`: strips URL userinfo (`scheme://user:secret@`), `password=…` / `pwd=…` query parameters, and any occurrence of the decrypted secret. **Unit tests**: a DSN with a password in it comes back without the password, and the useful part of the message survives.

- [ ] **Step 4: The allowlist check at connect time**
  `ensure_host_allowed(host, port, allowlist)` — resolve the host, check **every** resolved address against the allowlist, and refuse **before** the socket is opened (`FR-6`, `EC-13`). The M1 API-layer check (`calma/crates/calma-api/src/routes/connectors.rs:256`) stays as the first line of defence; the engine repeats it.

- [ ] **Step 5: Verify**
  Unit tests for the trait, the sanitizer and the allowlist helper; `cargo clippy --workspace --all-targets -- -D warnings`.

---

### Task 3: The PostgreSQL Engine — Discovery & Guarded Execution

**Files:**
- Create: `calma/crates/calma-connector/src/postgres.rs`

**Interfaces:**
- Consumes: `sqlx::PgPool` (feature `postgres`), `EngineContext`.
- Produces: `PostgresEngine` implementing `ConnectorEngine`.

- [ ] **Step 1: Connect**
  Build the DSN from the connector record (host/port/database/schema/username/password/tls) — **never** from free-form user input; the host is validated as a host name or IP literal (no URI userinfo smuggling). Connect with a bounded connect timeout.

- [ ] **Step 2: Discover the real schema**
  Query `information_schema` / `pg_catalog` for the schemas, tables, views, materialized views and their columns (name, data type, nullable, primary key). Return them as `DiscoveredTable` — zero mock tables ever (`FR-7`, `AC-5`).

- [ ] **Step 3: Execute a guarded query**
  `BEGIN READ ONLY` + `SET LOCAL statement_timeout = <caps.timeout_ms>` → run the statement → fetch up to `caps.max_rows + 1` rows (the extra row detects truncation) → stream and count the bytes → `COMMIT`/`ROLLBACK`. On timeout: cancel the statement, release the connection, return `QUERY_TIMEOUT` (`408`, `EC-5`).

- [ ] **Step 4: Verify**
  Unit tests with fixtures for the DSN builder and the row mapper; the real behaviour is covered by Task 7.

---

### Task 4: The ClickHouse Engine — Discovery & Guarded Execution

**Files:**
- Create: `calma/crates/calma-connector/src/clickhouse.rs`

**Interfaces:**
- Consumes: `reqwest` (`rustls-tls`), `arrow` (IPC reader), `EngineContext`.
- Produces: `ClickHouseEngine` implementing `ConnectorEngine`.

- [ ] **Step 1: Connect over HTTP(S)**
  `http(s)://host:port` with the credentials in the `X-ClickHouse-User` / `X-ClickHouse-Key` headers (**never** in the URL — a URL would leak the secret into logs and proxies). Port default `8123` (`8443` with TLS).

- [ ] **Step 2: Discover the real schema**
  `system.tables` + `system.columns` of the target database → schemas, tables, views, materialized views and their column types.

- [ ] **Step 3: Execute a guarded query**
  Append `FORMAT ArrowStream`, set `readonly=2`, `max_execution_time`, `max_result_rows`, `max_result_bytes`; decode the body with the Arrow IPC `StreamReader` and enforce the byte cap **while reading** (stop at `max_bytes` → `413 BYTE_LIMIT_EXCEEDED`). A non-2xx answer is sanitized (`redact.rs`) before it becomes `last_error`.

- [ ] **Step 4: Verify**
  Unit tests for the request builder (settings, headers, no secret in the URL) and the Arrow decoding; the real behaviour is covered by Task 7.

---

### Task 5: The `local_file` Engine — Upload, Inference & Parquet Materialization

**Files:**
- Create: `calma/crates/calma-connector/src/local_file.rs`
- Modify: `calma/crates/calma-api/src/routes/connectors.rs` (upload endpoint)

**Interfaces:**
- Consumes: `axum::extract::Multipart`, `datafusion`, `parquet`, `calma_core::AppConfig` (`data_dir`, `max_upload_bytes`).
- Produces: `POST /api/v1/connectors/upload` (`multipart/form-data`: `file`, `name`, `tableName`, optional `connectorId`) and the `local_file` engine.

- [ ] **Step 1: Stream the upload to disk**
  Stream the multipart part into `CALMA_DATA_DIR/uploads/<uuid><ext>`; the **client** file name never becomes a path component. Abort at `max_upload_bytes` → `413`, delete the partial file (`FR-8`, `EC-4`).

- [ ] **Step 2: Infer the schema and the row count**
  DataFusion reads the CSV/Parquet file and infers the Arrow schema and the row count. A malformed file → `400` with line-level details (`EC-4`).

- [ ] **Step 3: Materialize the Parquet dataset**
  Write `CALMA_DATA_DIR/parquet/<connector_id>/<table_id>.parquet` and register the table in `data_source_tables` (`table_type = 'parquet'`, `file_path`, `row_count`, `columns_json`). One `local_file` connector may hold **several** tables (`connectorId` optional; omitting it creates a new connector named `name`) — `FR-8`, `AC-6`.

- [ ] **Step 4: Query a local file**
  DataFusion `SessionContext` over the registered Parquet files only — "only the connector's own registered Parquet files may be visible" (`FR-10a.2`).

- [ ] **Step 5: Verify**
  API test with a generated CSV (no container needed): two uploads into one connector → two tables, `rowCount: 10000` on the first (`AC-6`).

---

### Task 6: The SQL Guard & the Query Plane

**Files:**
- Create: `calma/crates/calma-connector/src/sqlguard.rs`
- Create: `calma/crates/calma-api/src/routes/query.rs`
- Modify: `calma/crates/calma-api/src/routes/mod.rs` (wiring), `calma/crates/calma-api/src/routes/connectors.rs` (test + table toggle)

**Interfaces:**
- Consumes: `sqlparser` AST, `calma_store::ConnectorRepo` (the discovered tables), `QueryCaps`.
- Produces:
  - `sqlguard::guard(sql: &str, dialect: Dialect, known_tables: &[DiscoveredTable]) -> Result<GuardPlan, GuardError>`
  - `POST /api/v1/query/execute` → `QueryExecuteResponse { columns, rows, rowCount, truncated, elapsedMs }`
  - `PATCH /api/v1/connectors/:id/tables/:tableId` (admin only) → `{ isQueryable }`

- [ ] **Step 1: Parse with the connector's own dialect — fail closed**
  `PostgreSqlDialect`, `ClickHouseDialect`, `GenericDialect` (DataFusion). A parse error → `QUERY_NOT_READ_ONLY` (`400`). Nothing unparsable is ever forwarded (`FR-10a.1`, `AC-13`).

- [ ] **Step 2: Only read-only statement kinds**
  Allow `Query` and a plain `Explain`. Reject every other statement kind (DDL/DML), a multi-statement string, and `EXPLAIN ANALYZE` (it executes the mutation) — `FR-10`, `AC-7`.

- [ ] **Step 3: The per-dialect function denylist**
  PostgreSQL: `pg_read_file`, `pg_read_binary_file`, `pg_ls_dir`, `lo_import`, `lo_export`, `dblink*`, `pg_terminate_backend`, `pg_cancel_backend`, `set_config`, `nextval`, `setval`. ClickHouse: `url`, `s3`, `s3Cluster`, `hdfs`, `file`, `remote`, `remoteSecure`, `mysql`, `postgresql`, `jdbc`, `odbc`, `executable`. DataFusion: no DDL, no `CREATE EXTERNAL TABLE` — `FR-10a.2`, `AC-13`.

- [ ] **Step 4: Resolve every table reference**
  Walk the AST for table references (CTEs, subqueries, aliases, schema-qualified names). A reference that cannot be resolved to a `data_source_tables` row → `403` for non-admins (`FR-10a.4`). A resolved table with `is_queryable = false` → `403` for non-admins (`FR-10`).

- [ ] **Step 5: The query endpoint**
  `admin`/`editor` only; a `viewer` gets `403` (`FR-9`, `AC-4`). The caps are clamped server-side (`NFR-4`). The response carries `columns`, `rows`, `rowCount`, `truncated`, `elapsedMs` (`AC-7`). Timeout → `408 QUERY_TIMEOUT`; byte cap → `413 BYTE_LIMIT_EXCEEDED` (`EC-5`).

- [ ] **Step 6: The table toggle**
  `PATCH /api/v1/connectors/:id/tables/:tableId` (admin only) flips `is_queryable`. An `editor` querying a non-queryable table gets `403` (`AC-7`).

- [ ] **Step 7: Verify**
  Unit tests for the guard (pure fixtures: `DROP TABLE orders`, `SELECT 1; DELETE FROM orders`, `EXPLAIN ANALYZE DELETE FROM orders`, `url('http://169.254.169.254/…')`, `pg_read_file('/etc/passwd')`, unparsable SQL, an unknown table) and API tests for the RBAC and the caps.

---

### Task 7: Real-Container AC Tests & the CI Job

**Files:**
- Create: `calma/crates/calma-connector/tests/m2_connector_tests.rs`
- Modify: `.github/workflows/ci.yml` (new `container-tests` job)

**Interfaces:**
- Consumes: `testcontainers` + the pinned images of `calma/ci/versions.toml`.
- Produces: the AC-5 / AC-7 / AC-13 evidence.

- [ ] **Step 1: The container harness**
  Start `postgres:16-alpine` (with a `public.orders` table) and `clickhouse/clickhouse-server:24.8` (with an `analytics.events` table) via `testcontainers`; wait for the readiness probe; run the migrations of the SQLite metadata store into a temp dir.

- [ ] **Step 2: AC-5 — real discovery & audit**
  `editor` calls `POST /api/v1/connectors/{id}/test` → the real schemas/tables/columns land in `data_source_tables` with `is_queryable = true`, `status: "connected"`, and the mutation is in `audit_events`. An unreachable host / a wrong password → `200` with `success: false`, `status: "error"`, the **real** error message and **zero** mock tables (`AC-5`).

- [ ] **Step 3: AC-7 — the guarded query plane**
  `SELECT count(*) AS cnt FROM orders` → `200` with `columns`, `rows`, `rowCount`, `elapsedMs`. `DROP TABLE orders`, `SELECT 1; DELETE FROM orders`, `EXPLAIN ANALYZE DELETE FROM orders` → `400 QUERY_NOT_READ_ONLY`, and the target table still exists afterwards (the statement was never forwarded).

- [ ] **Step 4: AC-13 — defense in depth**
  `url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')` → `400 QUERY_NOT_READ_ONLY`; `pg_read_file('/etc/passwd')` → `400`; unparsable SQL → `400`.

- [ ] **Step 5: The CI job**
  A `container-tests` job on `ubuntu-latest` (Docker preinstalled) that runs `cargo test -p calma-connector --test m2_connector_tests`. It must not run the container tests in the existing `rust-checks` job (they need Docker).

---

### Task 8: The SPA Surfaces — Connectors & Query Console

**Files:**
- Modify: `calma/web/src/{api.ts,App.tsx}` (+ new components)

**Interfaces:**
- Consumes: the M2 endpoints.
- Produces: a connectors page (list, create, test, upload, table toggle) and a query console.

- [ ] **Step 1: The API client**
  Typed calls for the M2 endpoints. **Deferred review finding #3**: every `fetch` gets an `AbortSignal` timeout (the M1 client has a bare `fetch` at `calma/web/src/api.ts:105`).

- [ ] **Step 2: The connectors page**
  List the connectors with their status, create a connector, run the test, upload a file, toggle `isQueryable` (admins only).

- [ ] **Step 3: The query console**
  Run a SQL statement against a connected connector, show `columns`/`rows`/`rowCount`/`elapsedMs`, and show the `QUERY_NOT_READ_ONLY` message as a readable error.

- [ ] **Step 4: Verify**
  `npx tsc --noEmit` + `npm run build`; the SPA stays English and renders at `>= 1280x720` (`NFR-8`, human check).

---

### Task 9: The CI Strict Gate, Housekeeping & Documentation

**Files:**
- Create: `scripts/spec_validator.py` (vendored from the `spec-driven-workflow` skill, `~/.agents/skills/spec-driven-workflow/scripts/spec_validator.py`)
- Modify: `.github/workflows/ci.yml`
- Modify: `calma/Cargo.toml` (remove the dead workspace deps)
- Modify: `calma/README.md`

**Interfaces:**
- Consumes: the approved spec; the M2 endpoints.
- Produces: a CI that really runs the strict validator.

- [ ] **Step 1: The strict spec gate**
  The CI currently degrades to a substring check when the validator is absent (`.github/workflows/ci.yml:41-50` — the validator is **not** in the repository; it only exists at `~/.agents/skills/...` on this host). Vendor the script (stdlib only) into `scripts/spec_validator.py` and run it with `--strict` (score ≥ 80) in the `spec-validate` job.

- [ ] **Step 2: Remove the dead workspace dependencies**
  `tower-http`, `anyhow` and `thiserror` are declared but unused (`cargo` reports them as `unused workspace dependency` in every build). Remove them, or use them where they belong.

- [ ] **Step 3: The operator documentation**
  `calma/README.md`: the query plane (caps, the read-only guarantees, the ClickHouse/PostgreSQL prerequisites), the upload limits, and the `CALMA_QUERY_*` / `CALMA_MAX_UPLOAD_BYTES` variables.

- [ ] **Step 4: Verify**
  `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, `cargo audit`, `npx tsc --noEmit`, `npm run build`, and the container job green.

---

## M2 Exit Gate

| Gate | Requirement |
|---|---|
| Spec | `spec_validator.py --strict` score ≥ 80 on the approved spec (the **real** validator, vendored) |
| Format & lint | `cargo fmt --check` clean, `cargo clippy --workspace --all-targets -- -D warnings` clean |
| Tests | `cargo test --workspace` green, **including** the real-container AC-5/AC-6/AC-7/AC-13 tests |
| Security | `cargo audit` reports 0 unmitigated Critical/High advisories (`NFR-7`) |
| Web | `npx tsc --noEmit` + `npm run build` green |
| Zero simulation | No mock/demo table, no hardcoded credential, no `****` secret fallback anywhere in the tree |
| Evidence | The AC results are recorded in the SDD ledger with the date and the commit SHA |

## Explicitly Out of Scope for M2

- The sync engine (`FR-11`–`FR-13`, `FR-19`) — **M3** (needs `sync_runs`, the worker lease and the Arrow stream).
- Datasets, metrics, charts, dashboards, commits, diff, blame, rollback (`FR-14`–`FR-18`) — **M4**.
- The metric-expression guard at commit time (`FR-10a.5`) — the guard **function** ships in M2 (Task 6), the commit-time call site arrives with M4's `POST /api/v1/commits`.
- Multi-workspace tenancy — out of scope for Spec 01.
