# Calma Spec 01 — Foundation & End-to-End Vertical Slice

- **Author:** rasridho06 (with Antigravity)
- **Date:** 2026-12-19
- **Status:** Superseded by `2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (kept unchanged below for review traceability)
- **Reviewers:** rasridho06
- **Companion Roadmap:** `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md`

---

## Context

Calma replaces the legacy Next.js/Prisma prototype in `lentera-bi-platform-source/` with a single-binary, Apache-2.0 Rust platform. An audit on 2026-12-19 found **29 active npm vulnerabilities** (4 Critical, 13 High, 12 Moderate) in the legacy stack, stubbed authentication (`admin@lentera.io` / `admin123` fallback in `src/lib/auth.ts`), no-op credential encryption (`'****'` in `src/lib/crypto.ts`), simulated database connector tests, and unmerged `MergeRequest` records.

Spec 01 delivers the **first complete, Zero-Simulation vertical slice** inside `calma/`: real authentication and secret encryption, an embedded Vite/React 19 SPA served by `axum`, real connectors (PostgreSQL, ClickHouse over HTTP(S) `ArrowStream`, and multi-table local CSV/Parquet via Apache DataFusion), a guarded read-only SQL query plane, an async Arrow batch/incremental sync engine (`PostgreSQL → ClickHouse` `ReplacingMergeTree(_calma_version)`), Dashboard/Chart/Metric builders with draft/published isolation, and **Dual-Layer Change Tracking** (draft Undo/Redo + immutable workspace-level commits, structural diffs, blame, and rollback).

---

## Functional Requirements

### Runtime, Auth & Secret Security
- FR-1: The `calma` binary MUST support a `--role` CLI flag accepting `all` (default), `api`, or `worker`, and MUST serve the compiled static Vite/React SPA embedded via `rust-embed` from the same binary when role is `all` or `api` with zero Node.js runtime dependency.
- FR-2: The server MUST initialize a SQLite metadata store in WAL mode via `sqlx` using repository traits designed to allow a future PostgreSQL implementation, and MUST run idempotent schema migrations automatically on startup. Both `api` and `worker` roles in Spec 01 share the same host filesystem for SQLite WAL and `CALMA_DATA_DIR`.
- FR-3: The server MUST require a 32-byte encryption key from `CALMA_MASTER_KEY` (base64 or 64-char hex) when `CALMA_ENV=production` (fail-closed startup if missing or invalid), and MUST encrypt all connector passwords and secret fields with `AES-256-GCM` plus a unique random 96-bit nonce per record.
- FR-4: The server MUST provide multi-user authentication using `argon2id` password hashing, signed `HttpOnly`, `SameSite=Lax` session cookies (plus `Secure` flag in production), and RBAC enforcement for roles `admin`, `editor`, and `viewer`.
- FR-5: When the `users` table is empty, the server MUST refuse requests to protected endpoints until an initial `admin` user is created via `calma bootstrap-admin` CLI command or explicit first-run bootstrap endpoint gated by a one-time startup token (`CALMA_BOOTSTRAP_TOKEN` or printed once to stdout); it MUST NOT ship any hardcoded default password.

### Real Connectors & File Ingestion
- FR-6: Users with `admin` or `editor` role MUST be able to create, list, update, delete, and test real connectors of type `postgres`, `clickhouse`, and `local_file` (CSV/Parquet). Connector mutations MUST be recorded in `audit_events` (outside workspace VCS commits). The server MUST NEVER return simulated/demo tables or credentials in any API response.
- FR-7: Testing a `postgres` or `clickhouse` connector MUST open a real network connection (ClickHouse via HTTP(S) `8123`/`8443` using `reqwest` + `rustls` and `FORMAT ArrowStream`), verify credentials, discover real schemas/tables/columns, persist discovered metadata in `data_source_tables`, and update `status` to `connected` or `error` with the underlying error reason.
- FR-8: Uploading a CSV or Parquet file (multipart upload up to configured max size, default 200 MB) MUST stream the file to `CALMA_DATA_DIR/uploads/`, infer schema and row count using Apache DataFusion, persist a materialized Parquet dataset in `CALMA_DATA_DIR/parquet/`, and register it in `data_source_tables`. One `local_file` connector MUST support multiple uploaded tables (via optional `connectorId` on upload; omitting `connectorId` creates a new `local_file` connector named `name`).

### Guarded Read-Only SQL Query Plane
- FR-9: Users with `admin` or `editor` role MUST be able to execute ad-hoc read-only SQL queries (`SELECT`, `WITH ... SELECT`, plain `EXPLAIN`) against any `connected` `postgres`, `clickhouse`, or `local_file` (DataFusion) connector via `POST /api/v1/query/execute`. Users with `viewer` role MUST receive HTTP `403 Forbidden` on `/api/v1/query/execute` and MAY only trigger server-built queries bound to published dashboards/charts via `POST /api/v1/charts/:id/data`.
- FR-10: The query plane MUST reject non-read-only statements (DDL/DML such as `INSERT`, `UPDATE`, `DELETE`, `DROP`, `ALTER`, `TRUNCATE`, `CREATE`, `GRANT`, multi-statement `;` injection, and `EXPLAIN ANALYZE` which executes mutations in PostgreSQL) via SQL AST parsing (`sqlparser`). Discovered tables default to `is_queryable = true`, admins MUST be able to toggle `is_queryable` via `PATCH /api/v1/connectors/:id/tables/:tableId`, and non-admin queries referencing tables with `is_queryable = false` MUST be rejected with `403`. The server MUST enforce configurable `timeout_ms`, `max_rows`, and `max_bytes` caps.

### Native Arrow Batch / Incremental Sync Engine (`PostgreSQL → ClickHouse`)
- FR-11: Users with `admin` or `editor` role MUST be able to define and trigger a real sync pipeline from a `postgres` source table to a `clickhouse` target table supporting `full_snapshot` and `incremental` modes. Pipelines MUST require `primaryKey` (one or more non-null source key columns) and `cursorColumn` (with explicit `cursorType`: `'timestamp' | 'int64' | 'text'`) when `mode = 'incremental'`. If the ClickHouse target table does not exist, Calma MUST auto-create it as `ReplacingMergeTree(_calma_version)` ordered by `primaryKey` (where `_calma_version` is monotonic `UInt64` epoch-milliseconds/sequence for deterministic dedup on retries and boundary ties).
- FR-12: `POST /api/v1/sync-pipelines/:id/run` MUST enqueue a run with `status = 'queued'` and return HTTP `202 Accepted` (supporting optional `?wait=true` bounded wait for small smoke runs). Concurrent triggers of the same pipeline while a run is `queued` or `running` MUST return HTTP `409 Conflict`. The worker (`--role all` background task or `--role worker` process) MUST stream `Apache Arrow RecordBatch` chunks (default 10,000 rows), query incremental windows with `>= last_cursor_value` (relying on `ReplacingMergeTree(_calma_version)` to deduplicate boundary ties and failed-run retries idempotently), write `full_snapshot` runs into a temporary `_calma_staging` table and swap atomically via `EXCHANGE TABLES`, advance `last_cursor_value` only after target write acknowledgement, and record metrics in `sync_runs`.
- FR-13: Sync pipelines MUST map core PostgreSQL types (`BOOL`, `INT2/4/8`, `FLOAT4/8`, `NUMERIC/DECIMAL`, `TEXT/VARCHAR`, `UUID`, `JSON/JSONB` as JSON string, `DATE`, `TIMESTAMP/TIMESTAMPTZ` UTC) to Arrow/ClickHouse and enforce `schemaPolicy` (`auto_add_nullable` or `pause_and_warn`). Under `auto_add_nullable`, newly added nullable columns (or `NOT NULL` with `DEFAULT`) MAY be appended to the ClickHouse table; any dropped column, incompatible type family change, or precision-narrowing change MUST halt the run with `status = 'paused_schema_drift'` and structured drift details without mutating target data.

### BI Authoring & Draft/Published Isolation
- FR-14: Users with `admin` or `editor` role MUST be able to create, update, preview (`POST /api/v1/datasets/:id/preview`), and delete virtual **Datasets**, **Metrics** (`expression` in the underlying connector's SQL dialect, compiled through Calma's thin dialect adapter for identifier quoting, `LIMIT`, `timeGrain`, and typed parameterized filters — never raw string interpolation), **Charts** (bar, line, area, pie, scatter, table, KPI card rendered with ECharts), and **Dashboards** (canonical grid layout JSON, dashboard-level filters, attached charts).
- FR-15: Each Dashboard, Chart, Metric, and Dataset HEAD row MUST carry both `head_commit_id` and nullable `published_commit_id`. Calling `POST /api/v1/dashboards/:id/publish` (`admin` or `editor`) updates `published_commit_id` to the current `head_commit_id` for the dashboard and its attached charts/metrics/datasets. Users with `viewer` role MUST see **only** assets at their `published_commit_id` snapshot (WIP draft commits on `main` remain invisible to viewers until re-published).

### Dual-Layer Change Safety (Undo/Redo + Immutable Workspace Commits)
- FR-16: The Dashboard/Chart/Metric editor MUST maintain a client-side **Undo/Redo** command stack (`Ctrl+Z` / `Ctrl+Y` or `Ctrl+Shift+Z`) over draft mutations (widget move/resize, add/remove chart, filter edits, chart config edits, metric formula edits), coalescing rapid drag events and supporting at least 50 undo steps per editing session.
- FR-17: Saving changes MUST create an immutable **Workspace Commit** on branch `main` covering `dataset`, `metric`, `chart`, and `dashboard` assets (connectors are excluded so secrets can never enter VCS history). Each commit records `commit_id` (UUID), `parent_commit_id`, `author_user_id`, `message`, `created_at`, `content_hash` (SHA-256 of canonical workspace snapshot JSON), and per-asset `workspace_asset_changes` entries (`create`, `update`, `delete`).
- FR-18: Users with `admin` or `editor` role MUST be able to inspect commit history, compute a **structural JSON diff** between any two commits, view **blame** metadata (last commit, author, timestamp, message) for any dashboard/chart/metric/dataset field, and **rollback** either the entire workspace or selected `assetTargets[]` to a prior commit by appending a **new** commit (never deleting or mutating history). Viewers MUST receive `403` on commit history, diff, blame, and draft workspace endpoints.

---

## Non-Functional Requirements

- NFR-1: **Security & Zero Secret Leakage:** Password hashes MUST use `argon2id` (memory ≥ 19 MiB, iterations ≥ 2, parallelism ≥ 1). Decrypted secrets MUST NOT appear in HTTP responses, structured logs, error strings, `audit_events`, or commit snapshots (redacted to `"[REDACTED]"`).
- NFR-2: **API Latency:** Control-plane CRUD endpoints (`GET` lists, commit history, diff, blame) MUST respond in `< 200 ms` p95 for workspaces up to 500 assets and 2,000 commits on local SQLite WAL.
- NFR-3: **Sync Memory Bound:** Batch/incremental sync of a 1,000,000-row PostgreSQL table to ClickHouse MUST stream in bounded Arrow batches without exceeding `512 MiB` resident memory (RSS) above baseline.
- NFR-4: **Query Safety Caps:** `POST /api/v1/query/execute` and `POST /api/v1/charts/:id/data` MUST enforce hard server ceilings: `timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520` (20 MiB).
- NFR-5: **Binary Self-Containment:** `cargo build --release` (after `web/` static build) MUST emit one standalone `calma` executable that starts cleanly on Linux without Node.js, npm, Prisma, Java, OpenSSL dev headers, or Docker.
- NFR-6: **Observability:** The server MUST expose `GET /api/v1/health` (liveness + SQLite ping) and emit structured JSON logs (`tracing`) including `request_id`, `user_id`, HTTP method/path, status, and duration in milliseconds.
- NFR-7: **Licensing & Dependency Hygiene:** The workspace MUST declare `Apache-2.0` in `Cargo.toml` and `LICENSE`, and `cargo audit` MUST report zero unmitigated Critical/High advisories before release sign-off.
- NFR-8: **Accessibility & Global UX:** The SPA UI MUST be written in English, support keyboard navigation for core editor actions (`Ctrl+Z`/`Ctrl+Y`/`Ctrl+S`), and render cleanly on viewports `>= 1280x720`.

---

## Acceptance Criteria

### AC-1: Single-Binary Startup & Embedded SPA (FR-1, FR-2)
- **Given** a fresh Linux environment with no Node.js process running and a valid `CALMA_MASTER_KEY`
- **When** the operator executes `calma serve --role all --port 8080`
- **Then** SQLite WAL migrations complete automatically, `GET /api/v1/health` returns HTTP `200` with `{"status":"ok","db":"ok"}`, and `GET /` serves the embedded React SPA HTML (`Content-Type: text/html`).

### AC-2: Fail-Closed Master Key & Secret Encryption (FR-3)
- **Given** `CALMA_ENV=production` and `CALMA_MASTER_KEY` is unset or not 32 bytes
- **When** `calma serve` starts
- **Then** the process exits non-zero with a clear configuration error and does not bind the HTTP port.
- **Given** a valid `CALMA_MASTER_KEY` and an authenticated `admin` creates a `postgres` connector with password `"s3cr3t-pg-pass"`
- **When** inspecting the SQLite `connectors` table and the HTTP response of `GET /api/v1/connectors`
- **Then** the database stores ciphertext with a random nonce (plaintext `"s3cr3t-pg-pass"` is absent) and the API response omits the password field (`hasPassword: true`).

### AC-3: First-Run Admin Bootstrap Without Hardcoded Password (FR-4, FR-5)
- **Given** an empty `users` table
- **When** an unauthenticated caller requests `GET /api/v1/connectors` or attempts login with legacy `admin@lentera.io` / `admin123`
- **Then** the server responds with HTTP `401`.
- **When** the operator creates an admin via `calma bootstrap-admin --email ops@example.com --password <strong-password>` and logs in via `POST /api/v1/auth/login`
- **Then** the password is stored as an `argon2id` hash, an `HttpOnly` session cookie is issued, and subsequent requests to `GET /api/v1/auth/me` return role `"admin"`.

### AC-4: RBAC Enforcement for Viewer Role (FR-4, FR-6, FR-9, FR-15, FR-18)
- **Given** an authenticated user with role `"viewer"`
- **When** they call `GET /api/v1/dashboards` or `POST /api/v1/charts/:id/data` for a published dashboard
- **Then** the server returns HTTP `200`.
- **When** they call `POST /api/v1/query/execute`, `POST /api/v1/connectors`, `POST /api/v1/sync-pipelines`, `GET /api/v1/commits`, or `POST /api/v1/commits`
- **Then** the server returns HTTP `403 Forbidden`.

### AC-5: Real PostgreSQL and ClickHouse Connector Test & Audit (FR-6, FR-7)
- **Given** a reachable PostgreSQL instance with table `public.orders` and a reachable ClickHouse HTTP(S) instance with table `analytics.events`
- **When** an `editor` calls `POST /api/v1/connectors/{id}/test`
- **Then** real schemas, table names, and column types are persisted in `data_source_tables` with `is_queryable = true`, `status: "connected"` is returned, and connector creation/update is logged in `audit_events`.
- **When** an `editor` tests a connector pointing to an unreachable host or invalid password
- **Then** the server returns HTTP `200` with `success: false`, persists `status: "error"`, includes the real connection/auth error message, and returns zero mock/demo tables.

### AC-6: Multi-Table Streaming CSV/Parquet Ingestion via DataFusion (FR-8)
- **Given** an `editor` uploads a 10,000-row CSV file via `POST /api/v1/connectors/upload` creating a `local_file` connector, then uploads a second CSV passing that `connectorId`
- **When** both ingestions complete
- **Then** both Parquet files exist in `CALMA_DATA_DIR/parquet/`, both tables are registered under the same `local_file` connector in `data_source_tables` with inferred Arrow types, and the first table reports `rowCount: 10000`.

### AC-7: Guarded Read-Only SQL Query Execution & Table Toggle (FR-9, FR-10)
- **Given** a connected `postgres`, `clickhouse`, or `local_file` connector
- **When** an `editor` submits `SELECT count(*) AS cnt FROM orders` via `POST /api/v1/query/execute`
- **Then** the server returns HTTP `200` with `columns`, `rows`, `rowCount`, and `elapsedMs`.
- **When** an `editor` submits `DROP TABLE orders`, `SELECT 1; DELETE FROM orders`, or `EXPLAIN ANALYZE DELETE FROM orders`
- **Then** the server rejects the request with HTTP `400` and `code: "QUERY_NOT_READ_ONLY"` without forwarding the SQL.
- **When** an `admin` sets `is_queryable = false` on `orders` and an `editor` queries `orders`
- **Then** the server returns HTTP `403 Forbidden`.

### AC-8: Idempotent Async Arrow Sync PostgreSQL → ClickHouse (FR-11, FR-12)
- **Given** a PostgreSQL table `orders` with 25,000 rows (`id` PK, monotonic `updated_at` cursor) and a sync pipeline targeting a non-existent ClickHouse table `raw_orders`
- **When** an `editor` calls `POST /api/v1/sync-pipelines/{id}/run`
- **Then** the server responds HTTP `202 Accepted` with `status: "queued"`, auto-creates `raw_orders` with `ReplacingMergeTree(_calma_version) ORDER BY (id)`, streams all 25,000 rows in Arrow batches, finishes with `status: "success"`, `rowsRead: 25000`, `rowsWritten: 25000`, and advances `lastCursorValue` to max `updated_at`.
- **When** 500 new rows are inserted (including rows sharing the boundary `updated_at`) and the pipeline runs again
- **Then** `FINAL` row count in `raw_orders` equals exactly `25500` with zero duplicates.
- **When** a `full_snapshot` run executes against `raw_orders`
- **Then** data writes to a staging table and swaps atomically via `EXCHANGE TABLES`.

### AC-9: Sync Schema Drift Protection (FR-13)
- **Given** a sync pipeline configured with `schemaPolicy: "pause_and_warn"`
- **When** a source column in PostgreSQL changes type incompatibly (`INTEGER` → `TEXT`) or is dropped before the next run
- **Then** the sync run halts with `status: "paused_schema_drift"`, leaves existing target data and `lastCursorValue` intact, and surfaces the exact column drift details in `errorSummary`.

### AC-10: Dataset, Metric, Chart & Published Dashboard Isolation (FR-14, FR-15)
- **Given** an `editor` creates a virtual Dataset, Metric (`SUM(amount)`), ECharts bar Chart, attaches it to Dashboard `Sales`, commits `C1`, and calls `POST /api/v1/dashboards/{id}/publish`
- **When** a `viewer` opens Dashboard `Sales`
- **Then** the chart renders real aggregated data from commit `C1`.
- **When** the `editor` saves a draft commit `C2` renaming `Sales` to `"Sales WIP"` without calling publish
- **Then** the `viewer` continues seeing `"Sales"` from `C1` while the `editor` sees `"Sales WIP"` from `C2`.

### AC-11: Draft Undo/Redo Stack in Editor (FR-16)
- **Given** an `editor` opens a Dashboard draft containing 2 charts
- **When** they move Chart A, resize Chart B, delete Chart B, and press `Ctrl+Z` twice
- **Then** Chart B is restored to its pre-resize geometry; pressing `Ctrl+Y` once re-applies the resize without triggering a server commit until Save/Commit is clicked.

### AC-12: Immutable Commit, Structural Diff, Blame & Partial Rollback (FR-17, FR-18)
- **Given** commit `C1` created by Alice contains Dashboard `Sales` (`"Sales v1"`) and Metric `GMV` (`SUM(price)`)
- **When** Bob edits Dashboard title to `"Sales v2"` and Metric `GMV` to `SUM(net_price)` and saves commit `C2` with message `"Switch GMV to net price"`
- **Then** `GET /api/v1/commits/diff?from=C1&to=C2` returns exact JSON pointer diffs for both assets; `GET /api/v1/blame?assetType=metric&assetId=<id>` attributes `expression` to Bob at `C2`; and `POST /api/v1/commits/C1/rollback` with `{"assetTargets":[{"assetType":"metric","assetId":"<gmvId>"}]}` creates a **new** commit `C3` restoring `SUM(price)` while leaving Dashboard `Sales` at `"Sales v2"` and keeping `C1` and `C2` immutable.

---

## Edge Cases

- EC-1: **Target write fails mid-sync:** When ClickHouse disconnects after batch 2 of 5, the run MUST mark `status: "failed"`, keep `lastCursorValue` unchanged, and rely on `ReplacingMergeTree(_calma_version)` so the next retry deduplicates batches 1–2 cleanly without double-counting.
- EC-2: **Invalid or rotated `CALMA_MASTER_KEY`:** Attempting to decrypt stored connector secrets with a mismatched key MUST return HTTP `500` with `SECRET_DECRYPTION_FAILED` without logging ciphertext/key material or crashing the server.
- EC-3: **Concurrent commits on `main`:** When two editors submit commits referencing the same `parent_commit_id` simultaneously, SQLite serializes the write; the second caller MUST receive HTTP `409 Conflict` with `code: "HEAD_MOVED"` and the current `headCommitId`.
- EC-4: **Oversized or malformed CSV upload:** Exceeding `maxUploadBytes` MUST abort streaming with HTTP `413` and delete partial temp files; malformed UTF-8 or invalid CSV syntax MUST return HTTP `400` with line-level parse error details.
- EC-5: **Slow or runaway SQL query:** Exceeding `timeout_ms` or `max_bytes` MUST cancel the underlying execution stream, release connection resources, and return HTTP `408` (`QUERY_TIMEOUT`) or `413` (`BYTE_LIMIT_EXCEEDED`).
- EC-6: **Empty source table during sync:** Syncing a PostgreSQL table with 0 rows MUST succeed with `rowsRead: 0`, `rowsWritten: 0`, without resetting `lastCursorValue`.
- EC-7: **Asset deletion or partial rollback breaking references:** Deleting a Dataset referenced by a live Chart/Metric, or rolling back an asset to a snapshot that removes a referenced column/child asset, MUST return HTTP `409 Conflict` listing blocking dependent IDs unless bundled atomically in the same commit.
- EC-8: **SQLite busy lock contention:** `sqlx` SQLite connections MUST configure `journal_mode=WAL`, `foreign_keys=ON`, and `busy_timeout=5000`.
- EC-9: **Cross-origin / CSRF protection:** Mutating cookie-authenticated endpoints MUST reject mismatched `Origin` headers when `CALMA_ALLOWED_ORIGINS` is configured.
- EC-10: **Concurrent sync trigger:** Calling `POST /api/v1/sync-pipelines/:id/run` while another run for the same pipeline is `queued` or `running` MUST return HTTP `409 Conflict` (`SYNC_ALREADY_RUNNING`).

---

## API Contracts

All routes are prefixed with `/api/v1`. Error responses follow a single envelope:

```typescript
interface ApiError {
  error: {
    code:
      | 'UNAUTHORIZED'
      | 'FORBIDDEN'
      | 'NOT_FOUND'
      | 'CONFLICT'
      | 'HEAD_MOVED'
      | 'SYNC_ALREADY_RUNNING'
      | 'VALIDATION_ERROR'
      | 'QUERY_NOT_READ_ONLY'
      | 'QUERY_TIMEOUT'
      | 'BYTE_LIMIT_EXCEEDED'
      | 'SECRET_DECRYPTION_FAILED'
      | 'SCHEMA_DRIFT'
      | 'UPSTREAM_ERROR';
    message: string;
    details?: Record<string, unknown>;
  };
}
```

### Auth & Health
- `GET /api/v1/health` → `{ status: 'ok'; db: 'ok' | 'error'; version: string }`
- `POST /api/v1/auth/bootstrap` → creates first `admin` when `users` is empty (requires `bootstrapToken`)
- `POST /api/v1/auth/login` → sets `HttpOnly` session cookie
- `POST /api/v1/auth/logout` → revokes session & clears cookie
- `GET /api/v1/auth/me` → current user profile
- `POST /api/v1/users` (`admin` only) → create user with role

```typescript
type UserRole = 'admin' | 'editor' | 'viewer';

interface UserDto {
  id: string;
  email: string;
  name: string;
  role: UserRole;
  createdAt: string;
}

interface LoginRequest {
  email: string;
  password: string;
}
```

### Connectors, Table Allowlist & Upload
- `GET /api/v1/connectors`
- `POST /api/v1/connectors`
- `PATCH /api/v1/connectors/:id`
- `DELETE /api/v1/connectors/:id`
- `POST /api/v1/connectors/:id/test`
- `PATCH /api/v1/connectors/:id/tables/:tableId` (`admin` only) → `{ isQueryable: boolean }`
- `POST /api/v1/connectors/upload` (`multipart/form-data`: `file`, `name`, `tableName`, optional `connectorId`)

```typescript
type ConnectorType = 'postgres' | 'clickhouse' | 'local_file';

interface CreateConnectorRequest {
  name: string;
  type: ConnectorType;
  host?: string;
  port?: number;
  database?: string;
  schema?: string;
  username?: string;
  password?: string;
  tls?: boolean;
}

interface ConnectorDto {
  id: string;
  name: string;
  type: ConnectorType;
  host: string | null;
  port: number | null;
  database: string | null;
  schema: string | null;
  username: string | null;
  hasPassword: boolean;
  tls: boolean;
  status: 'connected' | 'disconnected' | 'error';
  lastError: string | null;
  lastTestedAt: string | null;
  tables: DiscoveredTableDto[];
}

interface DiscoveredTableDto {
  id: string;
  schemaName: string;
  name: string;
  tableType: 'table' | 'view' | 'materialized_view' | 'parquet';
  isQueryable: boolean;
  rowCount: number | null;
  columns: { name: string; dataType: string; nullable: boolean; isPrimaryKey: boolean }[];
}
```

### Query Plane
- `POST /api/v1/query/execute` (`admin` | `editor` only)

```typescript
interface QueryExecuteRequest {
  connectorId: string;
  sql: string;
  timeoutMs?: number; // capped at 60000
  maxRows?: number;   // capped at 50000
  maxBytes?: number;  // capped at 20971520
}

interface QueryExecuteResponse {
  columns: { name: string; arrowType: string }[];
  rows: unknown[][];
  rowCount: number;
  truncated: boolean;
  elapsedMs: number;
}
```

### Sync Pipelines (`PostgreSQL → ClickHouse`)
- `GET /api/v1/sync-pipelines`
- `POST /api/v1/sync-pipelines`
- `POST /api/v1/sync-pipelines/:id/run` (`?wait=true` optional; default HTTP `202 Accepted`)
- `GET /api/v1/sync-pipelines/:id/runs`

```typescript
type SyncMode = 'full_snapshot' | 'incremental';
type CursorType = 'timestamp' | 'int64' | 'text';
type SchemaEvolutionPolicy = 'auto_add_nullable' | 'pause_and_warn';

interface CreateSyncPipelineRequest {
  name: string;
  sourceConnectorId: string;
  sourceSchema: string;
  sourceTable: string;
  targetConnectorId: string;
  targetDatabase: string;
  targetTable: string;
  primaryKey: string[];
  mode: SyncMode;
  cursorColumn?: string;
  cursorType?: CursorType;
  schemaPolicy: SchemaEvolutionPolicy;
  batchSize?: number; // default 10000
}

interface SyncRunDto {
  id: string;
  pipelineId: string;
  status: 'queued' | 'running' | 'success' | 'failed' | 'paused_schema_drift';
  rowsRead: number;
  rowsWritten: number;
  bytesWritten: number;
  cursorBefore: string | null;
  cursorAfter: string | null;
  errorSummary: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  createdAt: string;
}
```

### BI Asset Definitions & Query Endpoints
- `GET /api/v1/workspace` (viewers receive `published` snapshots only; editors/admins receive `HEAD`)
- `GET /api/v1/dashboards`
- `POST /api/v1/dashboards/:id/publish` (`admin` | `editor`)
- `POST /api/v1/datasets/:id/preview` (`admin` | `editor`)
- `POST /api/v1/charts/:id/data` (`viewer` allowed for published charts; typed filter values compiled per dialect)

```typescript
type TimeGrain = 'hour' | 'day' | 'week' | 'month' | 'quarter' | 'year';
type ChartType = 'bar' | 'line' | 'area' | 'pie' | 'scatter' | 'table' | 'kpi';

interface DatasetDef {
  name: string;
  description?: string;
  connectorId: string;
  sql: string;
}

interface MetricDef {
  name: string;
  description?: string;
  datasetId: string;
  expression: string; // connector SQL dialect, e.g. SUM(amount)
  defaultTimeGrain?: TimeGrain;
  filterSql?: string;
}

interface ChartDef {
  name: string;
  description?: string;
  datasetId: string;
  chartType: ChartType;
  metricIds: string[];
  dimensionColumns: string[];
  timeColumn?: string;
  timeGrain?: TimeGrain;
  limit?: number;
  sort?: { column: string; direction: 'asc' | 'desc' }[];
  echartsOptions?: Record<string, unknown>;
}

interface DashboardDef {
  title: string;
  description?: string;
  layout: { chartId: string; x: number; y: number; w: number; h: number }[];
  filters: { id: string; column: string; operator: 'eq' | 'in' | 'gte' | 'lte' | 'between'; defaultValue?: unknown }[];
}

interface RuntimeFilter {
  filterId: string;
  value: string | number | boolean | (string | number)[] | null;
}

interface ChartDataRequest {
  filters?: RuntimeFilter[];
  maxRows?: number;
}
```

### Workspace VCS (Commits, Diff, Blame, Rollback)
- `GET /api/v1/commits?limit=50&cursor=<id>` (`admin` | `editor`)
- `POST /api/v1/commits` (`admin` | `editor`)
- `GET /api/v1/commits/diff?from=<commitId>&to=<commitId>` (`admin` | `editor`)
- `GET /api/v1/blame?assetType=<type>&assetId=<id>` (`admin` | `editor`)
- `POST /api/v1/commits/:id/rollback` (`admin` | `editor`)

```typescript
type AssetType = 'dataset' | 'metric' | 'chart' | 'dashboard';

interface AssetMutation {
  assetType: AssetType;
  assetId: string;
  action: 'create' | 'update' | 'delete';
  payload: DatasetDef | MetricDef | ChartDef | DashboardDef | null;
}

interface CreateCommitRequest {
  parentCommitId: string | null;
  message: string;
  mutations: AssetMutation[];
}

interface RollbackRequest {
  message?: string;
  assetTargets?: { assetType: AssetType; assetId: string }[]; // omitted = full workspace rollback
}

interface CommitDto {
  id: string;
  branch: string;
  parentCommitId: string | null;
  authorId: string;
  authorEmail: string;
  message: string;
  contentHash: string;
  changedAssets: { assetType: AssetType; assetId: string; action: 'create' | 'update' | 'delete' }[];
  createdAt: string;
}

interface StructuralDiffResponse {
  fromCommitId: string;
  toCommitId: string;
  entries: {
    assetType: AssetType;
    assetId: string;
    changeKind: 'added' | 'removed' | 'modified';
    fieldDiffs: { path: string; before: unknown; after: unknown }[];
  }[];
}

interface BlameResponse {
  assetType: AssetType;
  assetId: string;
  fields: {
    path: string;
    commitId: string;
    authorEmail: string;
    message: string;
    updatedAt: string;
  }[];
}
```

---

## Data Models

### `users`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| email | TEXT | NOT NULL, UNIQUE |
| name | TEXT | NOT NULL |
| password_hash | TEXT | NOT NULL (`argon2id` PHC string) |
| role | TEXT | NOT NULL, CHECK (`role IN ('admin','editor','viewer')`) |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |
| updated_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `sessions`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (SHA-256 of opaque token) |
| user_id | TEXT | NOT NULL, REFERENCES `users(id)` ON DELETE CASCADE |
| expires_at | TEXT | NOT NULL (RFC 3339 UTC) |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `audit_events`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| actor_id | TEXT | NULL, REFERENCES `users(id)` |
| action | TEXT | NOT NULL (`connector.create`, `connector.test`, `table.toggle_queryable`, `dashboard.publish`, `auth.login`, etc.) |
| target_type | TEXT | NOT NULL |
| target_id | TEXT | NULL |
| details_json | TEXT | NULL (redacted JSON) |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `connectors`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL, UNIQUE |
| type | TEXT | NOT NULL, CHECK (`type IN ('postgres','clickhouse','local_file')`) |
| host | TEXT | NULL |
| port | INTEGER | NULL |
| database_name | TEXT | NULL |
| schema_name | TEXT | NULL |
| username | TEXT | NULL |
| password_ciphertext | BLOB | NULL (`AES-256-GCM` ciphertext + auth tag) |
| password_nonce | BLOB | NULL (12-byte random nonce) |
| tls | INTEGER | NOT NULL DEFAULT 0 |
| status | TEXT | NOT NULL DEFAULT 'disconnected' |
| last_error | TEXT | NULL |
| last_tested_at | TEXT | NULL |
| created_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| created_at | TEXT | NOT NULL |
| updated_at | TEXT | NOT NULL |

### `data_source_tables`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` ON DELETE CASCADE |
| schema_name | TEXT | NOT NULL |
| name | TEXT | NOT NULL |
| table_type | TEXT | NOT NULL |
| file_path | TEXT | NULL (relative Parquet path under `CALMA_DATA_DIR/parquet/` for `local_file`) |
| is_queryable | INTEGER | NOT NULL DEFAULT 1 |
| row_count | INTEGER | NULL |
| columns_json | TEXT | NOT NULL (JSON array of column metadata) |
| updated_at | TEXT | NOT NULL |

*(Unique constraint on `(connector_id, schema_name, name)`.)*

### `sync_pipelines`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL, UNIQUE |
| source_connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` |
| source_schema | TEXT | NOT NULL |
| source_table | TEXT | NOT NULL |
| target_connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` |
| target_database | TEXT | NOT NULL |
| target_table | TEXT | NOT NULL |
| primary_key_json | TEXT | NOT NULL (JSON array of PK column names) |
| mode | TEXT | NOT NULL, CHECK (`mode IN ('full_snapshot','incremental')`) |
| cursor_column | TEXT | NULL (required when `mode = 'incremental'`) |
| cursor_type | TEXT | NULL, CHECK (`cursor_type IN ('timestamp','int64','text')`) |
| last_cursor_value | TEXT | NULL (canonical ISO-8601 UTC / integer string / text) |
| schema_policy | TEXT | NOT NULL, CHECK (`schema_policy IN ('auto_add_nullable','pause_and_warn')`) |
| target_schema_snapshot_json | TEXT | NULL (last synced Arrow column signature) |
| batch_size | INTEGER | NOT NULL DEFAULT 10000 |
| created_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| created_at | TEXT | NOT NULL |
| updated_at | TEXT | NOT NULL |

### `sync_runs`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| pipeline_id | TEXT | NOT NULL, REFERENCES `sync_pipelines(id)` ON DELETE CASCADE |
| status | TEXT | NOT NULL, CHECK (`status IN ('queued','running','success','failed','paused_schema_drift')`) |
| rows_read | INTEGER | NOT NULL DEFAULT 0 |
| rows_written | INTEGER | NOT NULL DEFAULT 0 |
| bytes_written | INTEGER | NOT NULL DEFAULT 0 |
| cursor_before | TEXT | NULL |
| cursor_after | TEXT | NULL |
| error_summary | TEXT | NULL |
| triggered_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| started_at | TEXT | NULL |
| finished_at | TEXT | NULL |
| created_at | TEXT | NOT NULL |

### `workspace_commits`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| branch | TEXT | NOT NULL DEFAULT 'main' |
| parent_commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` |
| author_id | TEXT | NOT NULL, REFERENCES `users(id)` |
| message | TEXT | NOT NULL |
| content_hash | TEXT | NOT NULL (SHA-256 hex) |
| snapshot_json | TEXT | NOT NULL (canonical workspace bundle of datasets, metrics, charts, dashboards) |
| created_at | TEXT | NOT NULL |

### `workspace_asset_changes`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| commit_id | TEXT | NOT NULL, REFERENCES `workspace_commits(id)` ON DELETE CASCADE |
| asset_type | TEXT | NOT NULL, CHECK (`asset_type IN ('dataset','metric','chart','dashboard')`) |
| asset_id | TEXT | NOT NULL |
| action | TEXT | NOT NULL, CHECK (`action IN ('create','update','delete')`) |
| before_json | TEXT | NULL |
| after_json | TEXT | NULL |

### `datasets` / `metrics` / `charts` / `dashboards` (HEAD + Published Pointers)
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL |
| definition_json | TEXT | NOT NULL (validated canonical asset payload) |
| head_commit_id | TEXT | NOT NULL, REFERENCES `workspace_commits(id)` |
| published_commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` |
| published_definition_json | TEXT | NULL (frozen snapshot served to `viewer` role) |
| updated_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| updated_at | TEXT | NOT NULL |

---

## Out of Scope

- OS-1: **`dbt-core` execution and `manifest.json` lineage parsing** — deferred to Spec 02 so Spec 01 stays verifiable without external Python tooling.
- OS-2: **Cron scheduling, DAG dependencies, retries, and backfill** — deferred to Spec 03; Spec 01 sync runs are manually triggered via API/UI.
- OS-3: **Built-in SQL+Python notebooks (`.ipynb`), Arrow IPC Python kernels, and Model Registry** — deferred to Spec 04.
- OS-4: **Streaming CDC (`pgoutput` logical replication + LSN checkpointing)** — deferred to Spec 05; Spec 01 delivers bounded Arrow batch/incremental sync with `ReplacingMergeTree(_calma_version)`.
- OS-5: **Multi-branch creation, Merge Requests, 3-way structural merge conflict resolution, Semantic Contract Impact Gate, and YAML Git export** — deferred to Spec 06; Spec 01 delivers single-branch (`main`) immutable commits, diff, blame, and rollback.
- OS-6: **Multi-host distributed worker coordination** — Spec 01 `api` and `worker` roles share one host SQLite WAL and `CALMA_DATA_DIR`; multi-host workers require PostgreSQL metadata store in a future phase.
- OS-7: **Additional connectors (MySQL, BigQuery, Snowflake, Redshift, S3), DuckDB optional backend, and portable cross-dialect metric AST** — deferred until Spec 01 passes against PostgreSQL, ClickHouse, and local CSV/Parquet.
- OS-8: **Real-time multi-user cursor presence over WebSocket** — excluded from Spec 01.
- OS-9: **Legacy Next.js/Prisma code deletion** — `lentera-bi-platform-source/` remains untouched as reference until Spec 06 parity check.
