# Calma

Calma is the **single-binary control plane and query plane** of the Lentera BI
platform (Spec 01, Milestones M1–M4). One executable serves the JSON API, the
embedded single-page application, the guarded read-only connector engines
(PostgreSQL, ClickHouse, local CSV/Parquet via Apache DataFusion), the native
Apache Arrow streaming sync engine (`PostgreSQL → ClickHouse`), the BI Studio
with Apache ECharts and immutable workspace VCS, and the operational commands —
there is no separate frontend server, no external service dependency and no
runtime dependency on Node.js. Spec 02 adds dbt projects and data contracts
(section 8d); only *running* dbt needs Python.

This document is the operator/developer guide for Spec 01 (Milestones M1–M4),
Spec 02 (Milestones M1–M3a), Spec 03, and Spec 04 (QC-1, QC-2). The dbt view in the SPA (M3b) and column
lineage (M3c) are planned but **not implemented**.

---

## 1. What is in the box

| Command | Purpose |
|---|---|
| `calma serve` | Runs the HTTP API, the embedded SPA and (role `all`) the workers and the scheduler. |
| `calma bootstrap-admin` | Creates the very first administrator account (only while the `users` table is empty). |
| `calma backup --output <path>` | Writes a consistent online backup of the SQLite metadata store. |
| `calma bench seed [--assets 500] [--commits 2000]` | Seeds a synthetic BI workspace and immutable VCS commit history into SQLite WAL (`NFR-2`, `NFR-10`). |
| `calma bench run [--iterations 40] [--max-p95-ms 200]` | Measures `p50`/`p95`/`p99`/`max` control-plane latencies in-process against the seeded store and fails non-zero if p95 exceeds `--max-p95-ms`. |

The binary never panics, never prints a secret and always exits with a
non-zero code and a message on stderr when a command fails.

### `calma serve`

```console
$ export CALMA_ENV=production
$ export CALMA_MASTER_KEY="$(openssl rand -hex 32)"
$ export CALMA_CONNECTOR_HOST_ALLOWLIST="10.20.0.0/16,db.internal"
$ export CALMA_ALLOWED_ORIGINS="https://calma.example.com"
$ export CALMA_DATA_DIR=/var/lib/calma
$ calma serve --role all --port 8080
{"timestamp":"...","level":"INFO","fields":{"message":"calma is listening","role":"all","port":8080,...}}
```

* `--role all` (default) — API + SPA + workers + scheduler in one process.
* `--role api` — API + SPA only: no run and no schedule is started.
* `--role worker` — workers and scheduler only; **no HTTP port is bound** at all.
* `--port <port>` — overrides `CALMA_PORT` for this process only.

The server binds `0.0.0.0` (all interfaces) on the configured port.

### `calma bootstrap-admin`

```console
$ calma bootstrap-admin --email ops@example.com --password 'StrongPass!2026' --name 'Ops Person'
calma: administrator 'ops@example.com' created
```

The command refuses to run when the `users` table is not empty — an existing
administrator is never overwritten. The password is stored as an
argon2id hash; the plaintext is never written to the database, a log line or
an error message. The minimum password length is 8 characters (the same
minimum the HTTP bootstrap endpoint enforces).

### `calma backup --output <path>`

```console
$ calma backup --output /var/backups/calma-2026-12-20.db
calma: backup written to '/var/backups/calma-2026-12-20.db'
```

---

## 2. Environment variable reference

| Variable | Required | Default | Meaning |
|---|---|---|---|
| `CALMA_ENV` | no | `development` | `development`/`test` or `production`. In `production` the master key and the host allowlist are mandatory and the process exits before it binds the port. |
| `CALMA_MASTER_KEY` | in `production` | — | The 32-byte root secret: **base64** or **64-character hex**. Generate one with `openssl rand -hex 32`. |
| `CALMA_CONNECTOR_HOST_ALLOWLIST` | in `production` | — | Comma-separated list of the hosts a connector may point at: an **IP address**, a **CIDR block** or a **hostname**. Must be non-empty in production. |
| `CALMA_ALERT_HOST_ALLOWLIST` | no | empty | Hosts, IP addresses, or CIDR blocks that an alert destination may use although they are private or have no HTTPS. Same format as the connector allowlist (see section 8e). |
| `CALMA_ALLOWED_ORIGINS` | no | empty | Comma-separated list of extra origins accepted by the CSRF guard (see section 3). |
| `CALMA_DATA_DIR` | no | `./data` | The directory that holds `calma.db` (and the development `master.key`). Resolved to an absolute path at startup. |
| `CALMA_BOOTSTRAP_TOKEN` | no | — | The one-time token of the first-run bootstrap. When set, it is **never printed**; when unset, the server prints a generated token once. |
| `CALMA_PORT` | no | `8080` | The TCP port of the HTTP server. `calma serve --port` overrides it. |
| `CALMA_SESSION_TTL_SECS` | no | `43200` | The lifetime of a session cookie. |
| `CALMA_SHUTDOWN_TIMEOUT_SECS` | no | `10` | The drain budget of the graceful shutdown. |
| `CALMA_QUERY_TIMEOUT_MS` | no | `30000` | Default per-query execution timeout in milliseconds (hard ceiling: `60000`). |
| `CALMA_QUERY_MAX_ROWS` | no | `10000` | Default maximum rows returned per query (hard ceiling: `50000`). |
| `CALMA_QUERY_MAX_BYTES` | no | `5242880` | Default maximum transferred bytes per query — 5 MiB (hard ceiling: `20971520` / 20 MiB). |
| `CALMA_MAX_UPLOAD_BYTES` | no | `209715200` | Maximum CSV/Parquet upload size in bytes — default 200 MiB (`FR-8`). |
| `CALMA_DBT_PROJECTS_ROOT` | no | — | Directory that `local_path` dbt projects must live under. Unset: `local_path` is rejected. |
| `CALMA_PYTHON` | no | — | A Python interpreter that already has `dbt-core` and the adapter. When set, Calma never invokes `uv` or the network to provision dbt. |
| `CALMA_UV_BIN` | no | found in `<data>/bin` or `PATH` | The `uv` binary used to create `<CALMA_DATA_DIR>/dbt-venv`. |
| `CALMA_UV_FIND_LINKS` | no | — | A wheelhouse for offline provisioning. |
| `CALMA_DBT_OFFLINE` | no | `false` | Forbids downloads: needs `CALMA_PYTHON` or `CALMA_UV_FIND_LINKS`, and blocks `dbt deps`. |
| `CALMA_LOG` / `RUST_LOG` | no | `info` | The `tracing` filter of the JSON log sink. `CALMA_LOG` wins over `RUST_LOG`. |

### `CALMA_MASTER_KEY`

The key must decode to **exactly 32 bytes**. Two encodings are accepted:

```console
# 64 hex characters (32 bytes)
$ export CALMA_MASTER_KEY="$(openssl rand -hex 32)"

# or base64
$ export CALMA_MASTER_KEY="$(openssl rand -base64 32)"
```

Any other value is rejected and the process exits non-zero. In `development`
mode an unset key is not an error: Calma generates one and stores it as
`<CALMA_DATA_DIR>/master.key` (mode `0600`) with a warning in the log. In
`production` an unset key is a hard error.

### `CALMA_CONNECTOR_HOST_ALLOWLIST`

```console
$ export CALMA_CONNECTOR_HOST_ALLOWLIST="10.20.0.0/16,192.168.1.10,db.internal"
```

* `10.20.0.0/16` — a CIDR block.
* `192.168.1.10` — a single IP address.
* `db.internal` — a hostname.

Every **resolved address** of a connector host must be covered by the
allowlist; a host that resolves to a forbidden address is rejected with
`400 VALIDATION_ERROR`.
In `development` mode an unset allowlist permits every connector host (with
a warning); in `production` it is mandatory and must be non-empty.

---

## 3. Deployment behind a hostname or TLS — READ THIS

The CSRF guard of the mutating, cookie-authenticated endpoints accepts **only**
these origins:

* `http://localhost:<port>`
* `http://127.0.0.1:<port>`
* every origin listed in `CALMA_ALLOWED_ORIGINS`

The guard deliberately does **not** trust the `Host` header of the request,
so a request that arrives at `http://host:8080` (or `https://host`) is
**rejected with `403 FORBIDDEN`** — on *every* mutating request — until
`CALMA_ALLOWED_ORIGINS` is set. The behaviour is safe (the guard fails
closed) and intentional, but it is invisible to the operator unless it is
configured.

The only mutating endpoints that are **not** behind the guard are the
unauthenticated ones: the login (`POST /api/v1/auth/login`) and the
first-run bootstrap (`POST /api/v1/auth/bootstrap`).

**Therefore: for any hostname other than `localhost`/`127.0.0.1` — including
every `https://` deployment — you MUST set `CALMA_ALLOWED_ORIGINS` to the
exact origin the browser uses.**

```console
# the browser opens https://calma.example.com
$ export CALMA_ALLOWED_ORIGINS="https://calma.example.com"

# a non-default port must be part of the origin
$ export CALMA_ALLOWED_ORIGINS="https://calma.example.com:8443"

# several origins, comma separated
$ export CALMA_ALLOWED_ORIGINS="https://calma.example.com,https://calma.example.com:8443"
```

Format rules for an entry: `scheme://host[:port]`, **no trailing slash**,
no path, no query, no fragment. The scheme must match the scheme the
browser uses — `https://calma.example.com` does *not* cover
`http://calma.example.com`. Without a matching entry every mutating
request answers:

```json
{ "error": { "code": "FORBIDDEN", "message": "cross-origin request rejected" } }
```

---

## 4. Production checklist

1. `CALMA_ENV=production`.
2. `CALMA_MASTER_KEY` is a valid 32-byte key (base64 or 64-char hex).
3. `CALMA_CONNECTOR_HOST_ALLOWLIST` is set and non-empty.
4. `CALMA_ALLOWED_ORIGINS` lists every origin the browser really uses
   (section 3) — otherwise every mutating request answers `403`.
5. `CALMA_DATA_DIR` points at a persistent, writable directory.
6. The build order of section 5 was respected.

The configuration is validated **before** the HTTP port is bound: a
production start without a valid master key or without a non-empty host
allowlist **exits with a non-zero code and never opens a socket**
(fail-closed).

```console
$ CALMA_ENV=production calma serve
calma: configuration error: CALMA_MASTER_KEY must be set to a 32-byte key (base64 or 64-char hex) when CALMA_ENV=production
$ echo $?
1
```

---

## 5. Build order — the SPA is embedded

The binary embeds the built SPA (`calma/web/dist`) at compile time, so the
SPA **must** be built before the Rust binary is compiled. The build script
of the CLI crate (`calma/crates/calma-cli/build.rs`) fails the build with an
actionable message when `calma/web/dist/index.html` is missing, so a binary
without a UI can never be produced by accident.

```console
$ cd calma/web && npm install && npm run build
$ cd .. && cargo build --release
```

(`npm ci` instead of `npm install` when the committed
`calma/web/package-lock.json` is used — that is what CI does.)

The resulting binary is self-contained: it needs no Node.js, no asset
directory and no network access at runtime.

---

## 6. First-run bootstrap

There are two ways to obtain the one-time bootstrap token:

1. **Configured:** set `CALMA_BOOTSTRAP_TOKEN` before the first start. The
   token is then **never printed** by the server — it is only used for the
   SHA-256 digest that the server keeps in memory.
2. **Generated:** leave `CALMA_BOOTSTRAP_TOKEN` unset and start the server
   against an **empty** `users` table. The server prints the token to
   **stdout exactly once**:

   ```console
   $ calma serve
   calma: first-run bootstrap token (printed once): 9f2c...
   ```

   The plain token exists only in that line; the server keeps only its
   SHA-256 digest. If the `users` table is already populated, the bootstrap
   is disabled entirely and no token is printed.

The token is consumed by `POST /api/v1/auth/bootstrap` (or by
`calma bootstrap-admin`, which creates the first administrator directly from
the command line).

---

## 7. Backup semantics

`calma backup --output <path>` performs an **online** SQLite `VACUUM INTO`
snapshot of `<CALMA_DATA_DIR>/calma.db`. The snapshot is consistent and safe
while `calma serve` is running and writing to the WAL.

* An **existing** target file is never overwritten: the command fails with
  `backup refused: backup target already exists: <path>`.
* The parent directory is created when it is missing (mode `0700`).
* The written file passes `PRAGMA integrity_check` (verified by the store
  and CLI test suites).
* **Run a backup before every upgrade.** A new release migrates the database
  when it starts, and an older release cannot open a migrated database. The only
  way back is the backup.

---

## 8. Operational notes

* **Logs:** structured **JSON on stderr** (stdout stays reserved for the
  one-time bootstrap token). The filter is `CALMA_LOG`, then `RUST_LOG`,
  then `info` by default.
* **Correlation:** every response carries an `x-request-id` header, and the
  same id appears in the access log line (`http_request`). Send your own
  `x-request-id` (max 128 characters) and it is propagated into the log.
* **Graceful shutdown:** `SIGTERM` and `SIGINT` start the drain. The drain
  budget is `CALMA_SHUTDOWN_TIMEOUT_SECS` (default `10` s) and it bounds
  **only the drain**, never the uptime. When the drain finishes, the
  metadata store is closed cleanly; if the drain exceeds the budget, the
  process exits with a non-zero code.
* **Errors:** every failure is reported inside the single error envelope
  `{"error": {"code", "message", "details"?}}` with a `SCREAMING_SNAKE_CASE`
  code, so a client can classify every failure of the API with the same
  code list.

---

## 8a. Guarded Read-Only Query Plane & Connectors (Milestone M2)

### Supported connector engines

| Type | Protocol | Prerequisites |
|---|---|---|
| `postgres` | Native PostgreSQL wire protocol (`sqlx`, `rustls`) | Recommended: a read-only database role (`GRANT SELECT`). Calma additionally runs every query inside `BEGIN TRANSACTION READ ONLY` with `SET LOCAL statement_timeout`. |
| `clickhouse` | HTTP(S) (`8123` / `8443`), `FORMAT ArrowStream`, credentials strictly in `X-ClickHouse-User` / `X-ClickHouse-Key` headers (never in the URL) | Recommended: a read-only ClickHouse user. Calma sends `readonly=2`, `max_execution_time`, `max_result_rows`, `max_result_bytes`, and disables HTTP redirects to block SSRF. |
| `local_file` | Embedded Apache DataFusion over materialized Parquet files under `<CALMA_DATA_DIR>/parquet/<connector_id>/` | No external server required. Only the connector's own registered Parquet files are mounted in its DataFusion session. |

### Defense-in-depth read-only guarantees (`FR-10`, `FR-10a`)

1. **Fail-closed AST parsing:** every SQL statement is parsed with the connector's own `sqlparser` dialect (`PostgreSqlDialect`, `ClickHouseDialect`, `GenericDialect`). Unparsable SQL, multi-statement `;` scripts, DDL/DML, `SELECT INTO`, row-locking clauses (`FOR UPDATE`), data-modifying CTEs, and `EXPLAIN ANALYZE` / `EXPLAIN (ANALYZE)` are rejected with `400 QUERY_NOT_READ_ONLY` before reaching any database.
2. **Function denylist:** side-effecting and SSRF functions (`pg_read_file`, `pg_ls_dir`, `lo_import`/`lo_export`, `dblink*`, `set_config`, `nextval`/`setval`, ClickHouse `url`, `s3`, `hdfs`, `file`, `remote`, `mysql`, `postgresql`, `jdbc`, `odbc`, `executable`, DataFusion `read_csv`/`read_parquet`) are blocked at the AST guard.
3. **Table access control:** discovered tables default to `isQueryable = true`; admins can toggle `PATCH /api/v1/connectors/:id/tables/:tableId`. Non-admin queries targeting a disabled or undiscovered table fail closed with `403 FORBIDDEN`.
4. **Hard server ceilings (`NFR-4`):** client-provided `timeoutMs`, `maxRows`, and `maxBytes` are always clamped down to the configured server values and hard ceilings (`60000 ms`, `50000 rows`, `20 MiB`). Streaming stops on cap breach with `408 QUERY_TIMEOUT` or `413 BYTE_LIMIT_EXCEEDED`.
5. **Upload limits (`FR-8`, `EC-4`):** `POST /api/v1/connectors/upload` streams uploads directly to server-generated UUID paths under `<CALMA_DATA_DIR>/uploads/` (client filenames never enter filesystem paths), aborts with `413 BYTE_LIMIT_EXCEEDED` and removes partial files if `CALMA_MAX_UPLOAD_BYTES` is exceeded, and returns `400 VALIDATION_ERROR` with line numbers on malformed UTF-8 / CSV files.
6. **Connect-time SSRF allowlist (`EC-13`):** `CALMA_CONNECTOR_HOST_ALLOWLIST` is verified at connector creation AND re-verified on every resolved DNS address immediately before opening a socket.

### Query Console (Spec 04)

Admins and editors get a SQL editor with highlighting, a searchable schema browser (click a name to insert it), autocomplete, and CSV download of the loaded rows. `Ctrl/Cmd+Enter` runs the selection, or the statement at the cursor. `Tab` indents; `Esc` then `Tab` leaves the editor.

- The draft text, connector, row limit and timeout are kept in the browser per user and removed on sign-out.
- Row limits above `CALMA_QUERY_MAX_ROWS` (10,000 by default) are cut to it, and the console says so. A result larger than `CALMA_QUERY_MAX_BYTES` is an error, not a partial result. Raise both variables to page through 50,000 rows.
- **Cancel** stops waiting. The database ends the query at the timeout at the latest; Calma does not send a cancel command to it.
- An error position is marked when the message names a line and column: parser messages (`at Line: n, Column: m`) and ClickHouse syntax errors (`(line n, col m)`). PostgreSQL errors carry no position here.
- Integers beyond 2^53 are sent as text, in query results and chart data, because a browser would round them.
- Every query execution for an existing connector is recorded in query history (`success`, `failed`, `rejected`, or `abandoned` on disconnect) without result rows; editors see only their own entries and admins see all. History is kept for 90 days and at most 1,000 entries per user.
- Saved queries (`Ctrl/Cmd+S`, `/api/v1/saved-queries`) are visible to all admins and editors, editable/deletable only by the owner or an admin, use optimistic locking (`version`), and write audit events without SQL text. Deleting a connector keeps its history and saved queries marked with no connector.

---

## 8b. Arrow Streaming Sync Engine & Worker (Milestone M3)

Calma includes a native Rust Apache Arrow streaming sync engine (`calma-sync`)
that replicates `PostgreSQL → ClickHouse` tables through the control-plane API
(`/api/v1/sync-pipelines*`, `admin` and `editor` only; hidden from `viewer`).
Metadata and run history live in SQLite migration `0002_m3_sync_engine.sql`
(`sync_pipelines`, `sync_runs`), where a partial unique index
(`WHERE status IN ('queued', 'running')`) enforces at most one active run per
pipeline.

### Sync modes & hard-delete limitation (`FR-11`, `FR-12`, `EC-14`)

| Mode | Behaviour | `deletesPropagated` |
|---|---|---|
| `full_snapshot` | Reads source rows, writes to `<target>__calma_staging_<run_seq>`, and atomically swaps via `EXCHANGE TABLES`. Target ClickHouse database must use the `Atomic` engine (validated at pipeline creation). Mid-stream failures drop the staging table and leave the live target untouched. | `true` |
| `incremental` | Re-reads from `cursor >= lastCursorValue - cursorLookbackSeconds` (default `300` s for `timestamp`, `0` otherwise), skips and counts `NULL` cursor rows in `rowsSkippedNullCursor`, and advances `lastCursorValue` only after ClickHouse acknowledges all writes and the run ends in `success` with at least one non-null cursor value (`EC-6`, `AC-9`). | `false` |

> **Incremental hard-delete limitation (`FR-11`):** Hard deletes in the source
> PostgreSQL table are **not** propagated in `incremental` mode. Run a
> `full_snapshot` sync (or use future CDC) when source deletes must be
> reflected in ClickHouse.

After a successful run, Calma reads the table list of the target connector again if
the target table or one of its columns is missing there. The new table can then be
queried without testing the connector. This works only for tables in the database of
the connector. A failed refresh is logged and does not fail the run.

Auto-created ClickHouse target tables use:

```sql
ENGINE = ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (<primaryKey>)
```

where `_calma_version UInt64` stores the monotonic `sync_runs.run_seq` and
`_calma_is_deleted UInt8` is written as `0` in Spec 01.

### Type safety, schema drift & connector integrity (`FR-6`, `FR-11`, `FR-13`)

* Unsupported PostgreSQL column types fail early at pipeline creation with
  `400 VALIDATION_ERROR` listing the offending columns unless explicitly added
  to `excludeColumns`.
* `NUMERIC(p,s)` with `p <= 76` maps to `Decimal(p,s)`; unconstrained `NUMERIC`
  maps to `String` and surfaces a warning in `GET /api/v1/sync-pipelines/:id`.
* `schemaPolicy`:
  * `auto_add_nullable` — automatically adds compatible nullable source columns.
  * `pause_and_warn` — halts the run with status `paused_schema_drift` without
    advancing `lastCursorValue`.
* Identifiers (schemas, tables, primary keys, cursor column, excluded columns)
  are strictly validated and quoted per dialect (`"..."` for PG, `` `...` ``
  for ClickHouse).
* Deleting a connector still referenced as `sourceConnectorId` or
  `targetConnectorId` by any pipeline is blocked with `409 Conflict` listing
  blocking pipeline IDs.

### Worker roles & lease/heartbeat recovery (`FR-19`, `NFR-11`)

* `calma serve --role all` (default) runs the HTTP API, embedded SPA, and
  `SyncWorker` in one process.
* `calma serve --role worker` runs the workers, the scheduler, and the alert
  delivery (no HTTP port bound).
* `calma serve --role api` serves only the HTTP API and SPA.

`SyncWorker` (`calma/crates/calma-sync/src/worker.rs`) claims queued jobs
atomically with conditional `UPDATE ... WHERE status = 'queued'`. Its default
timings are:

* **Poll interval:** `1 s`
* **Heartbeat interval:** `10 s`
* **Stale threshold:** `30 s` (`3 × 10 s`)

A background reaper marks any `running` job whose `heartbeat_at` is older than
the stale threshold as `failed` with `error_summary = 'WORKER_LOST'`, releasing
the partial unique index so the next `POST /api/v1/sync-pipelines/:id/run`
succeeds instead of remaining stuck on `409`. On `SIGTERM`/`SIGINT`, the worker
drains within `CALMA_SHUTDOWN_TIMEOUT_SECS`.

### Secrets, SSRF & memory bound (`NFR-1`, `NFR-3`, `NFR-10`, `EC-13`)

* Credentials are decrypted only inside `calma-sync`, sent to ClickHouse
  strictly via `X-ClickHouse-User` / `X-ClickHouse-Key` headers (never URLs),
  and redacted before persisting `errorSummary`. HTTP redirects are disabled
  and every resolved host address is checked against
  `CALMA_CONNECTOR_HOST_ALLOWLIST`.
* Sync streams bounded Arrow `RecordBatch` chunks (default `batchSize = 10000`
  rows) designed to stay within `512 MiB` resident memory (`VmRSS`) above
  baseline when syncing a 1,000,000-row PostgreSQL table (`NFR-3`, `NFR-10`).
  Real-container verification lives in
  `calma/crates/calma-sync/tests/m3_sync_tests.rs` (marked `#[ignore]` for
  hosts without Docker and run in CI `container-tests`).

### Descriptions, owners, change history & runs (Spec 01B)

Pipelines and dbt projects have a `description` and an owner (`ownerId`,
default: the creator; must be an enabled `admin` or `editor`).

Every create, update, delete, and upload of a pipeline, dbt project, or
connector writes one event to `audit_events` in the same transaction, with each
changed field before and after. Passwords are never recorded, only that one
changed. Each run stores the definition it was queued with and the columns it
added to the target.

**Deleting hides; it does not erase.** The row of a deleted pipeline, project,
or connector stays with `deleted_at` set, so its runs and events remain, and its
name can be used again. A deleted connector loses its stored password, its
uploaded files, and its discovered tables. There is no restore and no automatic
clean-up of old history.

| Endpoint (`/api/v1`, `admin` and `editor`) | Purpose |
|---|---|
| `GET /activity/runs` | Sync and dbt runs, newest first. Filters: `kind`, `processId`, `status`, `userId`, `from`, `to`. |
| `GET /activity/fires` | Schedule runs with their sync and dbt runs, newest first. Filters: `scheduleId`, `status`, `from`, `to`. |
| `GET /activity/changes` | Changes, newest first. Filters: `targetType`, `targetId`, `userId`, `from`, `to`. |
| `GET /owners` | ID and name of the users who may own a process. |

The lists return `{ items, nextCursor }`; pass `cursor` for the next page and
`limit` (default 50, at most 200). The **Activity** tab shows them. Events and
runs from before this version show "Details not recorded" or "Definition not
recorded".

---

## 8c. BI Authoring, Immutable VCS & Published Viewer (Milestone M4)

Calma Milestone M4 delivers the complete virtual BI layer and Git-like
workspace version control through `calma-bi`, SQLite migration
`0003_m4_bi_vcs.sql`, `/api/v1/{workspace,dashboards,datasets,charts,commits,blame}`,
and the embedded SPA (**BI Studio** + **Dashboards** viewer).

### Content-addressed immutable VCS (`FR-14`, `FR-17`, `FR-18`, `AC-12`)

* **All BI writes go through VCS:** there are no separate mutable CRUD write
  endpoints for `dataset`, `metric`, `chart`, or `dashboard`. Every create,
  update, delete, and rollback appends an immutable commit on branch `main` via
  `POST /api/v1/commits` or `POST /api/v1/commits/:id/rollback`. Connectors and
  secrets are excluded from VCS (`NFR-1`).
* **RFC 8785 JCS & SHA-256 blobs:** asset payloads are stored in `asset_blobs`
  keyed by the SHA-256 hex digest of their JCS canonical JSON. Dashboard
  `layout` arrays are keyed by `chartId` (`/layout/<chartId>/w`) and `filters`
  arrays by `id` (`/filters/<id>/operator`), so reordering items produces zero
  diff churn.
* **Optimistic concurrency (`EC-3`):** commits compare each mutated asset's
  `baseBlobHash` against `HEAD`. Stale `parentCommitId` edits touching disjoint
  assets fast-forward cleanly; overlapping edits fail with `409 HEAD_MOVED`.
* **Integrity guards (`EC-7`, `FR-6`):** deleting referenced assets, deleting a
  published dashboard without unpublishing first, deleting a connector used by
  a Dataset in `HEAD` or a published dashboard's pinned commit, or partial
  rollbacks that break live references return `409 Conflict`.

### Dashboard-pinned publishing (`FR-15`, `AC-4`, `AC-10`, `AC-15`)

* Only `dashboards` carry `published_commit_id`. `viewer` calls to
  `GET /api/v1/dashboards`, `GET /api/v1/workspace`, and
  `POST /api/v1/dashboards/:id/charts/:chartId/data` resolve the dashboard and
  every chart, metric, and dataset strictly from the dashboard's pinned commit
  tree — never from `HEAD`.
* Unattached chart IDs return `404 NOT_FOUND`.
* The SPA uses **Apache ECharts (`echarts ^6.1.0`, Apache-2.0)** with
  tree-shaken `bar`, `line`, `area`, `pie`, `scatter`, plus responsive `table`
  and `kpi` cards.

### ClickHouse `FINAL` syntax note (`FR-11`)

* Dataset SQL, Metric expressions/`filterSql`, and composed chart SQL are all
  validated by `calma_connector::sqlguard` at commit time and before execution
  (`FR-10a.5`, `AC-13`). Runtime filter values are always bound via typed
  engine parameters (`$1` in PostgreSQL/DataFusion, `{calma_pN:Type}` in
  ClickHouse).
* `sqlparser 0.63.0` accepts **unaliased** ClickHouse `FINAL` modifiers
  (e.g. `SELECT * FROM raw_orders FINAL`), but rejects aliased syntax
  (`SELECT * FROM raw_orders AS o FINAL`). Prefer unaliased table names in
  ClickHouse datasets querying `ReplacingMergeTree` tables.

### Client-side Undo/Redo & keyboard shortcuts (`FR-16`, `AC-11`, `OS-13`)

* **BI Studio** keeps a `100`-step immutable Undo/Redo stack (`>= 50`-step
  spec requirement) with `400 ms` coalescing of rapid edits to the same field
  (text fields and dashboard widget `X`/`Y`/`Width`/`Height`).
* Shortcuts: `Ctrl/Cmd+Z` (Undo), `Ctrl/Cmd+Y` or `Ctrl/Cmd+Shift+Z` (Redo),
  and `Ctrl/Cmd+S` (open Commit modal).
* Switching to another app tab keeps BI Studio mounted, so drafts and the
  Undo/Redo stack survive in-app navigation. Closing or reloading the browser
  tab with uncommitted drafts triggers the browser `beforeunload` warning.
  Signing out discards drafts.
* **Publish**, **Unpublish** and **Rollback** reload the workspace from `HEAD`,
  so they are disabled while uncommitted drafts exist. Commit or discard first.

### Control-plane benchmark (`NFR-2`, `NFR-10`)

```console
$ CALMA_DATA_DIR=/tmp/calma-bench calma bench seed --assets 500 --commits 2000
$ CALMA_DATA_DIR=/tmp/calma-bench calma bench run --iterations 40 --max-p95-ms 200
```

`calma bench run` drives `build_api_router` in-process across
`GET /api/v1/workspace`, `GET /api/v1/dashboards`, `GET /api/v1/commits`,
`GET /api/v1/commits/diff`, and `GET /api/v1/blame`, exiting non-zero if any
endpoint exceeds `--max-p95-ms`.

---

## 8d. dbt Projects & Data Contracts (Spec 02, Milestones M1–M2)

API only: the SPA has no dbt view yet. All routes need the `admin` or `editor`
role. Full contract:
`../docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md`.

| Endpoint (`/api/v1`) | Purpose |
|---|---|
| `GET /dbt/runtime` | Is a Python/dbt runtime available? |
| `GET`/`POST /dbt-projects`, `GET`/`PATCH`/`DELETE /dbt-projects/:id` | Manage projects (`managed_bundle` or, admin only, `local_path`). |
| `POST /dbt-projects/:id/bundle` | Upload a `.tar.gz` or `.zip` project (multipart field `file`). |
| `POST /dbt-projects/:id/artifacts` | Import `manifest` and optional `runResults` (50 MiB each); needs no Python. |
| `GET /dbt-projects/:id/nodes` | Catalog of models and columns. |
| `GET`/`POST /dbt-projects/:id/runs` | `parse`, `compile`, `run`, `test`, `build`, `seed`. |
| `GET /dbt-runs/:runId`, `POST /dbt-runs/:runId/cancel` | Run detail (`logTail`, node results) and cancel. |
| `POST /contracts/check`, `GET /contracts/checks` | Run and list data contract checks. |

A project targets a `postgres` or `clickhouse` connector and a `targetSchema`.
For ClickHouse, a run requires `targetSchema` to equal the connector database.

### Runtime

Without `CALMA_PYTHON`, the first run creates `<CALMA_DATA_DIR>/dbt-venv` with
`uv`, using the versions pinned in `ci/versions.toml`. The dbt worker runs in
`--role all` and `--role worker`. One run per project can be queued or running.
The run directory is deleted when the run ends; only `logTail` (256 KiB,
redacted) and the parsed results are kept.

### Known limits

* **Anyone who can upload or edit dbt project code can read the target
  connector's password** through dbt's own Jinja context. Grant `editor` only to
  people you trust with that credential (see FR-6 in the spec).
* Models with a custom `schema` config are not discovered after a ClickHouse run.
* Deleting a project during a bundle upload can leave an empty directory behind.

---

## 8e. Schedules and alerts (Spec 03)

A schedule starts up to 50 sync pipelines and then, when **all** of them
succeeded, one `dbt run`, `test`, or `build`. `admin` and `editor` manage
schedules in the **Schedules** tab or with `/api/v1/schedules`.

* **Time:** a cron expression with exactly five fields and an IANA time zone.
  Calma has its own time-zone data. When clocks change, a fixed time runs once,
  and an hourly schedule follows the real hours.
* **Who:** runs belong to the owner of the schedule, also after that user was
  disabled. "Run now" belongs to the user who pressed it.
* **Retries:** a sync that lost its connection, timed out, or met a server that
  is starting or full is tried again after 1 and 5 minutes. A run whose worker
  was lost, and a dbt run that a restart stopped, is tried once more after 1
  minute. Wrong passwords, schema drift, and failed dbt models or tests are not
  retried. Runs that you start by hand are never retried.
* **Downtime:** after a stop, only the newest missed time runs, and only if it is
  less than 24 hours old. Otherwise it is recorded as `missed`.
* **Overlap:** a time that comes while the schedule still runs is recorded as
  `skipped_overlap`.
* **Busy target:** if another run uses a pipeline or project, the schedule waits
  for up to 24 hours and then fails with `TARGET_BUSY`.
* **Deleting:** a pipeline or project that a schedule uses cannot be deleted
  (`409` with `scheduleIds`). A deleted schedule keeps its history.

### Alerts

An `admin` adds up to 10 destinations in the **Alerts** tab or with
`/api/v1/alert-destinations`. Every destination gets a message when a schedule

* starts to fail (`failed`), and again about once a day while it keeps failing
  (`still_failing`),
* works again after a failure (`recovered`),
* still runs after its own limit in minutes (`late`, optional).

Alerts can be turned off per schedule. Runs outside a schedule send none. An alert
names the failed runs and the kind of error. The error text stays in Activity,
because it can quote row data and SQL.

**Slack:** create an incoming webhook in Slack and paste its URL.

**Webhook:** Calma sends JSON with `type`, `timestamp`, and `data`, signed as in
[Standard Webhooks](https://www.standardwebhooks.com/). The receiver checks
`webhook-signature` with the signing secret (24 to 64 random bytes in base64, for
example from `openssl rand -base64 32`). A message can arrive twice; it then has
the same `webhook-id`.

**Delivery:** any answer other than `2xx` within 15 seconds counts as a failure.
Calma tries 6 times within about 8 hours and respects `Retry-After` up to one
hour. A newer event of the same schedule replaces an alert that still waits. The
**Alerts** tab shows the newest 50 results; Calma keeps them for 90 days.

**Allowed hosts:** a destination needs HTTPS and a public address. Calma checks
every address of the host before each attempt, does not follow redirects, and
uses no proxy. To send to a private host, put it on the list:

```console
$ export CALMA_ALERT_HOST_ALLOWLIST="alerts.internal,10.30.0.0/16"
```

Plain `http://` works only if the host **as written in the URL** is on the list.
In a setup with separate processes, set the variable for both the API and the
worker.

URLs and signing secrets are encrypted with `CALMA_MASTER_KEY` and never shown
again. After a key change, enter them again.

### Known limits

* Calma cannot report that it is down itself. Let an external monitor call
  `GET /api/v1/health` of the API. A process with `--role worker` has no HTTP
  port, so watch that process with your service manager.
* Each worker process runs one sync and one dbt run at a time. Schedules with the
  same time wait in the queue.

---

## 8f. Lineage and impact analysis (Spec 02 M3a)

The **Lineage** tab (`admin` and `editor`) shows how data moves from source tables
through sync pipelines and dbt to datasets, metrics, charts, and dashboards. Select an
object to see the schedules that run it and what a change of it affects. Calma
calculates the map from its own metadata on each request.

| Endpoint (`/api/v1`) | Purpose |
|---|---|
| `GET /lineage/graph` | All nodes and edges. With `focusNodeId`: only what is connected to it, by `direction` (`upstream`, `downstream`, `both`) and `maxDepth` (1 to 25, default 10). |
| `GET /lineage/impact?nodeId=…` | What the node affects, nearest first (`direction=upstream`: what it depends on). `truncated` is `true` if `maxDepth` cut something off. |

The graph shows the current draft (`HEAD`). The impact analysis also checks the version
that viewers see: a published dashboard is `critical` although its draft no longer uses
the table.

### Known limits

* Tables only: columns are not traced yet.
* A dashed table is not in the table list of its connector. It may not exist yet, or
  the connector has not been tested since it was created.
* Tables that a dataset reads through a table function (for example
  `cluster(...)`) are not on the map.

---

## 9. Repository layout

```
calma/
  crates/calma-core/       config, query caps, host allowlist, AES-256-GCM crypto, error envelope
  crates/calma-store/      SQLite (WAL) metadata store, discovered tables, sync & VCS tables, traits
  crates/calma-auth/       argon2id hashing, sessions, CSRF origin guard, RBAC
  crates/calma-connector/  PostgreSQL, ClickHouse, DataFusion engines, redaction, and SQL AST guard
  crates/calma-sync/       PostgreSQL -> Arrow -> ClickHouse sync engine, DDL/drift guard, SyncWorker
  crates/calma-bi/         BI asset models, RFC 8785 JCS, diff/blame, integrity, SQL dialect compiler
  crates/calma-dbt/        dbt bundles and artifacts, data contracts, runtime probe, runner and worker
  crates/calma-scheduler/  cron times with time zones and the loop that starts due schedules
  crates/calma-api/        the HTTP API: routes, DTOs, middleware, query, sync, BI & VCS planes
  crates/calma-cli/        the binary: serve / bootstrap-admin / backup / bench, embedded SPA
  web/                     the Vite + React + ECharts SPA and Playwright E2E QA suite (`npm run test:e2e`)
```

Local checks (the same commands as CI):

```console
$ cd calma/web && npm ci && npm run build
$ cd .. && cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace
```

Tests marked `#[ignore]` need Docker and run in the CI `container-tests` job.

The specs of the platform live in `../docs/superpowers/specs/`, the plan and
the ledger of this milestone in `../.superpowers/sdd/`.
