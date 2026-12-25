# Calma Spec 02 — `dbt` Integration, Data Contracts & Unified Lineage

- **Author:** rasridho06 (with Antigravity)
- **Date:** 2026-12-22 (Approved: 2026-12-22)
- **Status:** Approved for M1 and M2. The M3 amendments of 2026-12-25 are a draft: M3 MUST NOT start before the owner approves them (see "M3 Amendments")
- **Reviewers:** rasridho06
- **Companion Roadmap:** `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md`
- **Foundation Spec:** `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (Merged in PR #13, commit `6aa3f22`)

---

## Context

In the legacy prototype (`lentera-bi-platform-source/`), transformation, lineage, and contract verification were simulated or disconnected from real warehouse execution. Specifically, `lentera-bi-platform-source/src/app/api/transforms/route.ts:15-36` stored transform code as raw text rows in SQLite without a `dbt` execution engine; `lentera-bi-platform-source/prisma/schema.prisma:18,49` treated `"dbt"` as a static string tag on unlinked lineage edges; and `lentera-bi-platform-source/src/lib/query/contract-check.ts:9,33-98` evaluated uniqueness, nullability, and accepted-value contracts in JavaScript over an in-memory preview slice of at most 50 rows rather than querying the warehouse.

With Spec 01 merged to `main` (`6aa3f22`, 2026-12-22), Calma already provides an authenticated single-binary control plane (`calma-cli`, `calma-api`, `calma-auth`), AES-256-GCM connector secret storage with host allowlisting (`calma-core`, `calma-connector`), async SQLite-backed worker leases (`calma-sync`), guarded read-only SQL execution over PostgreSQL 16, ClickHouse 24.8 LTS, and Apache DataFusion (`calma-connector::sqlguard`), and content-addressed BI assets (`Dataset`, `Metric`, `Chart`, `Dashboard`) with dashboard-pinned publishing (`calma-bi`, `calma-store`). However, users still lack a Zero-Simulation transformation layer between synced raw tables (`ReplacingMergeTree` / PostgreSQL schemas) and governed BI datasets, cannot trace column-level or table-level impact from an upstream schema change down to published dashboards, and cannot enforce warehouse-backed data contracts.

Spec 02 introduces crate `calma-dbt` and extends `calma-store`, `calma-bi`, `calma-api`, `calma-cli`, and `calma/web/` to deliver four capabilities without building a custom Jinja clone: (1) a **managed `dbt-core` subprocess runner** provisioned via `uv` (with pre-provisioned `CALMA_PYTHON` and wheelhouse `CALMA_UV_FIND_LINKS` overrides for air-gapped hosts, while keeping core Spec 01 features operational when Python is absent); (2) a **native Rust parser** for real `dbt` `manifest.json` (v10–v12; verified `v12` on `dbt-core 1.11.6`, 2026-12-22) and `run_results.json` (v4–v6; verified `v6` on `dbt-core 1.11.6`, 2026-12-22); (3) **warehouse-executed Data Contract Checks** unifying `dbt` model contracts/tests with VCS-tracked `Dataset` contracts; and (4) an **end-to-end Table & Column Lineage Graph** with cycle-safe Breadth-First Search (BFS) impact analysis from physical source tables and sync pipelines through `dbt` models to `HEAD` and published BI dashboards.

Spec 02 remains scoped to **one workspace per Calma instance** and manual/API-triggered `dbt` runs; cron scheduling, cross-task DAG orchestration, and automatic retries belong to Spec 03 (which plugs into `calma-dbt` once both specs land, per Roadmap Proposal P1).

### Delivery Milestones

Spec 02 ships in sequential milestones. M3 is split into M3a, M3b, and M3c. Every milestone MUST pass its exit-gate Acceptance Criteria in CI before the next milestone starts.

| Milestone | Scope | FRs | Exit Gate (ACs) |
|---|---|---|---|
| **M1 — Artifact Parser, Project Registry & Contracts** | SQLite schema migration, project bundle upload & `local_path` guard, native Rust `manifest.json` / `run_results.json` parser, manual artifact import API, VCS-tracked `DatasetDef.contract` extension, warehouse SQL contract check engine | FR-1, FR-2, FR-7, FR-8, FR-12, FR-13 | AC-2, AC-6, AC-10, AC-11 |
| **M2 — Managed `uv` `dbt-core` Runner & Worker Isolation** | Python/`uv` runtime probe & air-gapped overrides, async `dbt_runs` worker queue with heartbeat lease & `WORKER_LOST` recovery, process-group timeout kill, sanitized child env + ephemeral `env_var` `profiles.yml`, post-run `data_source_tables` catalog sync, real-container `dbt-postgres` & `dbt-clickhouse` execution | FR-3, FR-4, FR-5, FR-6, FR-9 | AC-1, AC-3, AC-4, AC-5, AC-7 |
| **M3a — Table Map & Impact** | Catalog refresh after a sync, table and asset graph, cycle-safe BFS impact for `HEAD` and pinned dashboards, schedules on nodes, Lineage screen | FR-10, FR-14 (without `column`), FR-15 (2, without columns), FR-15 (3, impact), FR-16, FR-17, FR-18 | AC-8 (table part), AC-9 (without `column`), AC-13, AC-14, AC-15, AC-16 |
| **M3b — dbt Screen** | Runtime status, projects, bundle and artifact upload, runs with log and results, contract checks | FR-15 (1), FR-15 (3, contracts) | AC-12 (without the column drawer) |
| **M3c — Column Lineage** | Column lineage with `sqlparser`, impact by `column`, column drawer | FR-11, FR-14 (`column`), FR-15 (2, columns) | AC-8 (column part), AC-9, AC-12, AC-17 |

### M3 Amendments (2026-12-25, draft)

M3 was written before process tracking (Spec 01B) and schedules (Spec 03) existed. A check against `main` at `76215f3` found five points to decide:

| # | Finding | Amendment |
|---|---|---|
| A1 | The catalog `data_source_tables` is refreshed only by a connector test (`calma-api/src/routes/connectors.rs`) and after a dbt run (`calma-dbt/src/worker.rs`). The target of a new sync is therefore missing from the graph, and an `editor` cannot use it in a dataset. | FR-17, AC-14 |
| A2 | Schedules have no place in the ten node types. | FR-18, AC-15: shown on pipelines and dbt projects, not as an eleventh type |
| A3 | `SELECT *` is not covered, although staging models often use it. | FR-11, AC-17 |
| A4 | An asset can differ between `HEAD` and a pinned commit, but nodes carry no version. | FR-10: the graph shows `HEAD`; FR-14 also checks pinned commits |
| A5 | M3 is too large for one pull request. | M3a, M3b, M3c |

---

## Functional Requirements

### Project Registry, Source Bundles & Air-Gapped Python/`uv` Runtime
- FR-1: Users with `admin` or `editor` role MUST be able to create, list, inspect, update, and delete `dbt` projects bound to an existing `postgres` or `clickhouse` connector (`targetConnectorId`) and a non-empty `targetSchema`. Binding a `dbt` project to a `local_file` connector MUST fail with HTTP `400` (`VALIDATION_ERROR`). Deleting a connector referenced by any `dbt` project MUST return HTTP `409 Conflict` listing the blocking `dbt` project IDs (extending Spec 01 `FR-6`). All project mutations MUST be recorded in `audit_events`.
- FR-2: Each `dbt` project MUST use one of two source modes:
  1. **`managed_bundle` (`admin` | `editor`):** Uploaded as a `.tar.gz` or `.zip` archive (bounded by `CALMA_MAX_UPLOAD_BYTES`) via `POST /api/v1/dbt-projects/:id/bundle`. The server MUST validate that `dbt_project.yml` exists at the archive root, compute a SHA-256 `bundle_hash`, extract files into `CALMA_DATA_DIR/dbt/projects/<id>/src/`, and reject archives containing path traversal (`..`), absolute paths, symlinks, hardlinks, device entries, or `.py` model files under `models/` (Python execution is deferred to Spec 04) with HTTP `400` (`VALIDATION_ERROR`). Any `profiles.yml` included in an uploaded archive MUST be stripped and ignored so user-uploaded plaintext credentials or custom profile hooks are never used.
  2. **`local_path` (`admin` only):** References an existing directory on the server host. `local_path` MUST be rejected unless `CALMA_DBT_PROJECTS_ROOT` is configured at startup, and the canonicalized `realpath` of the project directory (and every file/symlink inside it) MUST reside strictly under `CALMA_DBT_PROJECTS_ROOT`; otherwise the server MUST reject creation/execution with HTTP `400` (`VALIDATION_ERROR`). Editors attempting to create or modify a `local_path` project MUST receive HTTP `403 Forbidden`.
- FR-3: The core `calma` binary MUST start and serve all Spec 01 capabilities (`auth`, `connectors`, `query`, `sync-pipelines`, `workspace`, `dashboards`, `commits`) plus Spec 02 artifact import (`FR-8`), lineage (`FR-10`, `FR-11`), impact analysis (`FR-14`), and dataset contract checks (`FR-12`) even when Python and `uv` are completely absent from the host. `GET /api/v1/dbt/runtime` (`admin` | `editor`) MUST probe and report runtime availability without side effects. When no usable Python/`dbt` runtime can be resolved or provisioned, triggering a subprocess `dbt` run (`FR-5`) MUST fail explicitly with HTTP `503 Service Unavailable` and `code: "DBT_RUNTIME_UNAVAILABLE"`.
- FR-4: When executing a `dbt` subprocess run, `calma-dbt` MUST resolve the Python environment in deterministic precedence order:
  1. **`CALMA_PYTHON` (Pre-provisioned / Air-Gapped Interpreter):** If `CALMA_PYTHON` is set, the worker MUST verify the interpreter and invoke `python -m dbt.cli.main` directly without running `uv` or making network requests. If `dbt-core` or the required adapter (`dbt-postgres` or `dbt-clickhouse`) is missing in `CALMA_PYTHON`, the run MUST fail with `DBT_RUNTIME_UNAVAILABLE` listing the missing Python package.
  2. **Managed `uv` Virtualenv (`CALMA_DATA_DIR/dbt-venv/`):** Otherwise, the worker MUST acquire an advisory file lock (`CALMA_DATA_DIR/dbt-venv.lock`) and initialize or verify an isolated `uv` virtualenv using `CALMA_UV_BIN` (or `uv` on `PATH` / `CALMA_DATA_DIR/bin/uv`) with the pinned versions from `calma/ci/versions.toml` (`dbt-core`, `dbt-postgres`, `dbt-clickhouse`). When `CALMA_UV_FIND_LINKS` is set, `uv pip install` MUST run with `--no-index --find-links <CALMA_UV_FIND_LINKS>`. When `CALMA_DBT_OFFLINE=true` and neither `CALMA_PYTHON` nor `CALMA_UV_FIND_LINKS` provides the packages, provisioning MUST fail closed without attempting outbound internet access.

### Isolated Subprocess Execution, Ephemeral Profiles & Async Worker Queue
- FR-5: Users with `admin` or `editor` role MUST be able to enqueue asynchronous `dbt` runs via `POST /api/v1/dbt-projects/:id/runs` returning HTTP `202 Accepted` (with optional `?wait=true` bounded wait up to 30 s for fast smoke/compile runs). Supported commands are `parse`, `compile`, `run`, `test`, `build`, and `seed`. Optional `select` and `exclude` node selectors MUST match the strict allowlist regex `^[A-Za-z0-9_.*:+@,\- ]{1,256}$` and MUST NOT start with `-` (preventing CLI flag injection); `fullRefresh: boolean` passes `--full-refresh` only on `run` and `build`. Enqueueing a run while another run for the same `dbt_project_id` has `status IN ('queued', 'running')` MUST return HTTP `409 Conflict` with `code: "DBT_ALREADY_RUNNING"`.
- FR-6: **Credential & Environment Isolation.** Before spawning `dbt`, the worker MUST re-validate the target connector's host against `CALMA_CONNECTOR_HOST_ALLOWLIST` (including post-DNS IP resolution, matching Spec 01 `FR-6`), decrypt the connector password in memory, and generate an ephemeral `profiles.yml` inside a per-run directory (`CALMA_DATA_DIR/dbt/runs/<run_id>/profiles/`, mode `0700`) that references `{{ env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD') }}` rather than writing the plaintext secret to disk. The child process MUST be spawned with a cleared environment (`Command::env_clear()`) populated ONLY with a minimal safe allowlist (`PATH`, `HOME` set to the ephemeral run directory, `TMPDIR`, `VIRTUAL_ENV`, `PYTHONIOENCODING=utf-8`, `DO_NOT_TRACK=1`, `DBT_SEND_ANONYMOUS_USAGE_STATS=false`, and `DBT_ENV_SECRET_CALMA_TARGET_PASSWORD`), ensuring `CALMA_MASTER_KEY` and `CALMA_BOOTSTRAP_TOKEN` NEVER enter the `dbt`/Python process environment. On run completion or failure, the ephemeral `profiles/` directory MUST be deleted and any occurrence of the decrypted password in captured `stdout`, `stderr`, `run_results.json`, or error summaries MUST be redacted to `"[REDACTED]"`.
  *Amendment 2026-12-23:* the variable carries the `DBT_ENV_SECRET_` prefix so dbt refuses it outside `profiles.yml`/`packages.yml`; `targetSchema` and connector profile fields containing Jinja delimiters are rejected; `dbt deps` receives an empty password; parsed manifest free-text fields are redacted before persisting. **Known limit:** dbt exposes adapter credentials to project Jinja (`{{ adapter.config.credentials.password }}`, reproduced on `dbt-core 1.11.6` / `dbt-clickhouse 1.10.0`). Anyone who can upload or edit project code can therefore use and read the target connector's credential. Redaction only masks the literal value in Calma's own storage; it cannot stop an encoded copy or a write to the warehouse.
  *Amendment 2026-12-23:* for a `clickhouse` target, a run fails with `VALIDATION_ERROR` unless `targetSchema` equals the connector's database (`default` when unset), because catalog discovery reads only that database. Artifact import is not restricted.
- FR-9: **Worker Lease, Crash Recovery, Cancellation & Process-Group Cleanup.** The `dbt` worker loop (active under `--role all` and `--role worker`) MUST claim `queued` runs via an atomic conditional `UPDATE`, maintain `worker_id` and `heartbeat_at` at least every 10 s, and mark stale `running` rows whose `heartbeat_at` exceeds `3 × heartbeat interval` (30 s) as `failed` with `error_summary = "WORKER_LOST"`. Each `dbt` subprocess MUST run in its own POSIX process group (`process_group(0)`). If a run exceeds `timeoutSecs` (configurable per project/run, default `600` s, hard ceiling `3600` s), if an `admin`/`editor` calls `POST /api/v1/dbt-runs/:runId/cancel`, or if `calma serve` receives `SIGTERM`/`SIGINT`, the worker MUST send `SIGTERM` followed (after a 5 s grace window) by `SIGKILL` to the entire child process group so no orphan Python/`dbt` processes survive. After a `run`, `build`, or `seed` command finishes with `status = 'success'` (or partial node execution before failure), the worker MUST automatically refresh `data_source_tables` discovery on the project's `targetConnectorId` so materialized tables and views are immediately visible to the query plane.

### Native Rust Artifact Parsing (`manifest.json` & `run_results.json`)
- FR-7: `calma-dbt` MUST implement a native Rust parser (`serde_json`) for `dbt` `manifest.json` (supporting schema versions `v10`, `v11`, and `v12`) and `run_results.json` (supporting schema versions `v4`, `v5`, and `v6`). Artifacts with unsupported `metadata.dbt_schema_version` URIs or malformed JSON MUST be rejected with `UNSUPPORTED_DBT_ARTIFACT_VERSION` or `VALIDATION_ERROR`. From `manifest.json`, the parser MUST persist into SQLite:
  - Models, seeds, snapshots, singular/generic tests, and sources (`unique_id`, `resource_type`, `package_name`, `name`, `database_name`, `schema_name`, `relation_name`/`alias`, `materialization`, `raw_code`, `compiled_code`, `description`, `tags_json`, `contract_enforced`, `depends_on_json`).
  - Declared node/source columns (`column_name`, `data_type`, `description`, `not_null`, `is_unique`, `accepted_values_json`) synthesized from both `columns` metadata/constraints and attached generic schema tests (`not_null`, `unique`, `accepted_values`, `relationships`).
  From `run_results.json`, the parser MUST persist per-node execution outcomes (`status`, `execution_time_ms`, `rows_affected`, `failures`, `compiled_code`, redacted `message`) linked to the `dbt_run_id`.
- FR-8: Users with `admin` or `editor` role MUST be able to upload pre-built `manifest.json` (and optional `run_results.json`) directly via `POST /api/v1/dbt-projects/:id/artifacts` (bounded to `50 MiB` per artifact) without invoking Python/`dbt` on the Calma host. Importing valid artifacts MUST record a synthetic `dbt_runs` row with `command = 'artifact_import'`, atomically replace the project's active `dbt_nodes` / `dbt_node_columns` catalog snapshot, and rebuild the project's lineage edges (`FR-10`, `FR-11`).

### Unified Table & Column Lineage Graph
- FR-10: Calma MUST compute and serve a **Unified Table/Asset Lineage DAG** (`GET /api/v1/lineage/graph`) spanning ten canonical node types across Spec 01 and Spec 02: `source_table`, `sync_pipeline`, `warehouse_table`, `dbt_source`, `dbt_model` (covering models, seeds, and snapshots), `dbt_test`, `dataset`, `metric`, `chart`, and `dashboard`. Edges MUST be derived deterministically from real metadata without manual fake links:
  1. `source_table` → `sync_pipeline` → `warehouse_table` from `sync_pipelines` matched against `data_source_tables` by `(connector_id, schema_name, name)`.
  2. `warehouse_table` → `dbt_source` and `dbt_model` → `warehouse_table` by matching the project's `target_connector_id` and normalized `(schema_name, identifier/alias)` against `data_source_tables`.
  3. `dbt_source` / `dbt_model` → `dbt_model` / `dbt_test` from `manifest.json` `depends_on.nodes`.
  4. `warehouse_table` / `dbt_model` / `source_table` → `dataset` by parsing `DatasetDef.sql` with `sqlparser` in the connector's dialect (reusing Spec 01 table-reference resolution across CTEs, subqueries, and joins).
  5. `dataset` → `metric` / `chart` → `dashboard` from workspace VCS definitions.

  The graph MUST show the assets of `HEAD`; pinned commits are part of impact analysis only (`FR-14`). Deleted pipelines, projects, and connectors MUST NOT appear. A table that a pipeline, project, or dataset names but the catalog does not contain MUST still get a node, with `materializedInWarehouse: false`.
- FR-11: Calma MUST extract **Column-Level Lineage** (`GET /api/v1/lineage/columns`) in pure Rust using `sqlparser` AST analysis across:
  1. `SyncPipeline` column mappings (`source_table.col` → `warehouse_table.col`, excluding `exclude_columns`).
  2. `dbt` model `compiled_code` (falling back to `raw_code` only when Jinja delimiters `{{` / `{%` are absent). When a model's SQL still contains uncompiled Jinja (`compiled_code` absent), table-level edges from `manifest.json` MUST be emitted with `confidence: "verified"`, while column-level extraction for that model MUST mark node column lineage status as `"uncompiled"` rather than guessing with regex.
  3. `DatasetDef.sql` projections, `MetricDef.expression` / `filterSql` column references, and `ChartDef.dimensionColumns` / `timeColumn`.
  `SELECT *` and `alias.*` MUST be expanded when the columns of the source are known from the catalog, from declared `dbt` columns, or from a query that was already expanded. Otherwise the node MUST have `columnLineageStatus: "partial"`, and no column edge may be guessed.
  Each column lineage edge MUST record `sourceNodeId`, `sourceColumn`, `targetNodeId`, `targetColumn`, `transformKind` (`"direct" | "derived" | "aggregated" | "filtered"`), and `confidence` (`"verified" | "inferred" | "partial"`).

### Warehouse-Backed Data Contract Checks & BFS Impact Analysis
- FR-12: `DatasetDef` (Spec 01 VCS-tracked BI asset) MUST accept an optional `contract` field (`DatasetContractDef`) committed through `POST /api/v1/commits` so contract edits participate in Undo/Redo, content-addressed `asset_blobs` (preserving identical SHA-256 hashes for existing `DatasetDef` blobs where `contract` is omitted), canonical JSON sorting (`columns` keyed by `name` for stable `/contract/columns/<name>/...` diff and blame paths), rollback, and dashboard-pinned publishing. A `DatasetContractDef` specifies `columns[]` (`name`, `expectedType`, `nullable`, `unique`, `acceptedValues`) and optional `freshness` (`maxAgeSeconds`, `timestampColumn`).
- FR-13: Calling `POST /api/v1/contracts/check` (`admin` | `editor`) for either a `dataset` (having `DatasetDef.contract`) or a `dbt_model` (having `manifest.json` declared column types/constraints/tests) MUST execute **real read-only validation queries** against the backing warehouse connector (`postgres`, `clickhouse`, or `local_file` DataFusion) subject to `QueryCaps` (`NFR-4`), never sampling an incomplete in-memory preview array. Specifically, the engine MUST verify:
  1. **Schema presence & normalized type family compatibility** (`missing_column`, `incompatible_type`) against live connector metadata / `LIMIT 0` Arrow schema.
  2. **Nullability, uniqueness, accepted values, and freshness** (`null_violation`, `uniqueness_violation`, `accepted_values_violation`, `freshness_violation`) via guarded single-pass aggregate `SELECT` queries reporting exact violation row counts, persisting every check outcome in `contract_check_runs` and emitting an `audit_events` record.
- FR-14: Calling `GET /api/v1/lineage/impact` (`admin` | `editor`) with `nodeId`, optional `column`, `direction` (`"downstream"` default or `"upstream"`), and `maxDepth` (`1..=25`, default `10`) MUST execute a deterministic, cycle-safe **Breadth-First Search (BFS)** over the unified lineage graph and return impacted assets ordered by shortest hop distance (`distance`), annotated with `severity`:
  - `"critical"`: any **published Dashboard** (`published_commit_id IS NOT NULL`) — evaluated against **both** the current `main` `HEAD` tree and every active `published_commit_id` snapshot tree so a physical table/column change affecting an older pinned dashboard is never missed — along with the pinned Charts, Metrics, and Datasets feeding it.
  - `"high"`: unpublished `HEAD` Dashboards/Charts/Metrics/Datasets, downstream `dbt_model` nodes, and Datasets/Models with enforced Data Contracts referencing the impacted table or column.
  - `"info"`: downstream `dbt_test` nodes and non-contracted intermediate nodes.

### Catalog & Schedules (M3 Amendments)
- FR-17: After a successful sync, Calma MUST refresh the catalog of the target connector if the target table is missing from it or the sync added columns. The refresh MUST keep table IDs and `is_queryable`, as the refresh after a `dbt` run does. If it fails, Calma MUST log a warning and MUST NOT change the result of the sync.
- FR-18: `sync_pipeline` and `dbt_model` nodes MUST list the schedules that run their pipeline or project (`id`, `name`, `paused`). Deleted schedules MUST NOT be listed. Schedules MUST NOT be nodes, because no data flows through them.

### Embedded SPA Studio & RBAC
- FR-15: The embedded React 19 SPA (`calma/web/`) MUST provide a **`dbt & Lineage`** workspace view for `admin` and `editor` users supporting: (1) `dbt` runtime status banner, project creation, bundle upload, command trigger (`parse`/`compile`/`run`/`test`/`build`), and redacted run log + per-model `run_results` inspection; (2) interactive Unified Lineage DAG exploration with upstream/downstream focus filtering and column-level lineage drill-down; and (3) one-click Data Contract Check execution and BFS Impact Analysis preview highlighting `"critical"` published dashboards.
- FR-16: Users with `viewer` role MUST receive HTTP `403 Forbidden` on all `/api/v1/dbt/*`, `/api/v1/dbt-projects/*`, `/api/v1/dbt-runs/*`, `/api/v1/lineage/*`, and `/api/v1/contracts/*` endpoints, preserving Spec 01's strict separation where viewers access only published dashboards.

---

## Non-Functional Requirements

- NFR-1: **Zero Secret Leakage Across Subprocesses & Artifacts:** Decrypted connector passwords, `CALMA_MASTER_KEY`, and `CALMA_BOOTSTRAP_TOKEN` MUST NOT be written as plaintext to `profiles.yml`, `calma.db`, `manifest.json`, `run_results.json`, `dbt_runs.log_tail`, structured HTTP logs, or API error responses. `CALMA_MASTER_KEY` and `CALMA_BOOTSTRAP_TOKEN` MUST be stripped from `dbt` child process environments (`FR-6`).
- NFR-2: **Artifact Parse & Lineage Latency:** Parsing a 500-node `manifest.json` + `run_results.json` and persisting catalog + lineage metadata into SQLite WAL MUST complete in `< 1,500 ms` p95 on local storage; `GET /api/v1/lineage/graph` and `GET /api/v1/lineage/impact` (up to 1,000 unified nodes and 3,000 edges) MUST respond in `< 200 ms` p95.
- NFR-3: **Bounded Worker Memory & Log Storage:** `dbt` subprocess stdout/stderr capture MUST stream through a ring/tail buffer capped at `262,144 bytes` (256 KiB) per run, and artifact upload endpoints MUST enforce a hard `52,428,800 bytes` (50 MiB) body cap so runaway `dbt --debug` output or oversized JSON uploads cannot exhaust host RAM (`<= 256 MiB` Calma RSS overhead above baseline during `dbt` runs).
- NFR-4: **Subprocess & Contract Query Timeouts:** Every `dbt` subprocess run MUST enforce a wall-clock timeout (`timeout_secs <= 3600`, default `600`) with full POSIX process-group termination (`SIGTERM` → 5 s → `SIGKILL`). Every SQL query generated by `POST /api/v1/contracts/check` MUST pass `calma-connector::sqlguard` and execute within Spec 01 `QueryCaps` (`timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520`).
- NFR-5: **Core Binary Independence:** The `calma` release binary MUST retain zero mandatory runtime dependency on Python, `uv`, Node.js, or Docker (`FR-3`). Air-gapped deployments MUST work with `CALMA_PYTHON` or `CALMA_UV_FIND_LINKS` + `CALMA_DBT_OFFLINE=true` with zero outbound internet traffic.
- NFR-6: **Observability & Auditability:** Structured `tracing` JSON logs MUST emit `dbt_project_id`, `dbt_run_id`, `command`, `status`, and `duration_ms` for every `dbt` execution and contract check, and SQLite `calma backup --output <path>` (`VACUUM INTO`) MUST include all Spec 02 tables consistently while online.
- NFR-7: **Zero-Simulation CI Verification:** Every AC touching `dbt` execution, warehouse catalog sync, or SQL contract checks MUST run in CI against real **PostgreSQL 16** (`postgres:16-alpine`) and **ClickHouse 24.8 LTS** (`clickhouse/clickhouse-server:24.8`) containers plus real `dbt-core` (`dbt-postgres` and `dbt-clickhouse` pinned in `calma/ci/versions.toml`). Mocked `dbt` CLI binaries are forbidden in AC integration tests (unit tests for timeout/signal edge cases MAY use tiny fixture scripts).
- NFR-8: **Dependency & Build Footprint Hygiene:** New Rust crates in `calma-dbt` MUST be pure-Rust (`Apache-2.0` / `MIT`), pass `cargo clippy --workspace --all-targets -- -D warnings` and `cargo audit` with zero Critical/High advisories, and avoid heavy C/C++ native build dependencies so local incremental/dev builds stay low-memory.

---

## Acceptance Criteria

### AC-1: Core Platform Operates Without Python & Reports Runtime Probe (FR-3, FR-4, NFR-5)
- **Given** a host environment where `CALMA_DBT_OFFLINE=true`, `CALMA_PYTHON` points to a non-existent path, and no pre-built `dbt-venv` exists
- **When** `calma serve --role all` starts and an `editor` queries Spec 01 endpoints (`GET /api/v1/health`, `GET /api/v1/workspace`), calls `GET /api/v1/dbt/runtime`, imports a `manifest.json` artifact, and triggers `POST /api/v1/dbt-projects/{id}/runs`
- **Then** `GET /api/v1/health` and `GET /api/v1/workspace` return HTTP `200`, `GET /api/v1/dbt/runtime` returns HTTP `200` with `available: false`, artifact import succeeds with HTTP `200`, and `POST /api/v1/dbt-projects/{id}/runs` fails explicitly with HTTP `503` and `code: "DBT_RUNTIME_UNAVAILABLE"`.

### AC-2: `dbt` Project Registration, Connector Guard & Archive Traversal Defense (FR-1, FR-2)
- **Given** an authenticated `editor` and two connectors: `pg_main` (`postgres`) and `csv_uploads` (`local_file`)
- **When** the `editor` creates a `dbt` project targeting `csv_uploads`
- **Then** the server rejects the request with HTTP `400` (`VALIDATION_ERROR`).
- **When** the `editor` creates a `managed_bundle` project targeting `pg_main`, then attempts to delete `pg_main` via `DELETE /api/v1/connectors/{pgId}`
- **Then** connector deletion is rejected with HTTP `409 Conflict` listing the blocking `dbt` project ID.
- **When** the `editor` uploads a `.tar.gz` bundle containing `../escape.sql`, a symlink, or `models/evil.py`, or attempts to register a `local_path` project
- **Then** the malicious archive upload is rejected with HTTP `400` (`VALIDATION_ERROR`), and the `local_path` request by an `editor` is rejected with HTTP `403 Forbidden` (and for an `admin`, rejected with HTTP `400` whenever `CALMA_DBT_PROJECTS_ROOT` is unset or the canonical path escapes `CALMA_DBT_PROJECTS_ROOT`).

### AC-3: Real `dbt-postgres` & `dbt-clickhouse` Execution via Managed/Pinned Runtime (FR-4, FR-5, FR-9, NFR-7)
- **Given** real PostgreSQL 16 (seeded with `public.raw_orders` synced to ClickHouse 24.8 LTS `analytics.raw_orders`), a `dbt` project targeting ClickHouse (and a second project targeting PostgreSQL) with staging view `stg_orders`, mart table `fct_daily_revenue`, and `not_null`/`unique` schema tests
- **When** an `editor` uploads the project bundle and calls `POST /api/v1/dbt-projects/{id}/runs` with `{"command":"build"}`
- **Then** the server responds HTTP `202 Accepted`, the worker executes real `dbt build`, the run reaches `status: "success"`, `fct_daily_revenue` exists as a real materialized table in the target warehouse with exact aggregated totals queryable via `POST /api/v1/query/execute`, and `data_source_tables` on the target connector automatically includes `stg_orders` and `fct_daily_revenue`.

### AC-4: Ephemeral Profile Secret Isolation & Child Environment Sanitization (FR-6, NFR-1)
- **Given** `CALMA_MASTER_KEY` and `CALMA_BOOTSTRAP_TOKEN` are set on `calma serve`, and a `postgres` connector uses password `"SuperS3cretDbtPass!99"`
- **When** a `dbt` project executes `compile` or `run` (including a model attempting to inspect or fail with the connection password in an error message)
- **Then** the generated `profiles.yml` during execution contains `env_var('DBT_ENV_SECRET_CALMA_TARGET_PASSWORD')` rather than `"SuperS3cretDbtPass!99"`, the child process environment does not contain `CALMA_MASTER_KEY` or `CALMA_BOOTSTRAP_TOKEN`, the ephemeral `profiles/` directory is deleted after the run finishes, and `"SuperS3cretDbtPass!99"` never appears in `calma.db`, `dbt_runs.log_tail`, or any HTTP API response.

### AC-5: CLI Selector Sanitization & Concurrent Run Locking (FR-5)
- **Given** a registered `dbt` project
- **When** an `editor` calls `POST /api/v1/dbt-projects/{id}/runs` with `{"command":"run","select":"--profiles-dir=/etc"}` or `{"command":"run","select":"stg_orders; rm -rf /"}`
- **Then** the server rejects the request immediately with HTTP `400` (`VALIDATION_ERROR`) before enqueueing a run.
- **When** run `R1` for the project is `queued` or `running` and a second `POST /api/v1/dbt-projects/{id}/runs` arrives for the same project
- **Then** the second request receives HTTP `409 Conflict` with `code: "DBT_ALREADY_RUNNING"`.

### AC-6: Native Rust `manifest.json` & `run_results.json` Parsing & Direct Import (FR-7, FR-8)
- **Given** a `dbt` project and real `dbt-core` `manifest.json` (v12) and `run_results.json` (v6) artifacts containing 2 sources, 4 models (`view`, `table`, `incremental`), 5 columns with `not_null`/`unique`/`accepted_values` tests, and 1 failed test result
- **When** an `editor` posts both files to `POST /api/v1/dbt-projects/{id}/artifacts` on a host without Python
- **Then** the server returns HTTP `200`, persists all 2 sources, 4 models, tests, column constraints, `depends_on` references, and per-node execution timings/statuses (`pass` vs `fail`), and exposes them via `GET /api/v1/dbt-projects/{id}/nodes`.
- **When** an `editor` uploads an artifact with `"dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v99.json"`
- **Then** the server rejects it with HTTP `400` and `code: "UNSUPPORTED_DBT_ARTIFACT_VERSION"` leaving existing catalog nodes intact.

### AC-7: Subprocess Timeout, Run Cancellation & `WORKER_LOST` Lease Recovery (FR-9, NFR-4)
- **Given** a `dbt` run executing a long-running query (`SELECT pg_sleep(60)`) with `timeoutSecs: 3`
- **When** 3 seconds elapse
- **Then** the worker terminates the entire `dbt` process group, marks the run `status: "failed"` with `errorSummary` containing `"DBT_RUN_TIMEOUT"`, and zero child Python/`dbt` processes remain alive.
- **Given** a worker process crashes (`SIGKILL`) mid-run leaving a `dbt_runs` row in `status = 'running'`
- **When** a worker restarts and the 30-second heartbeat lease expires
- **Then** the stale run transitions to `status: "failed"` with `errorSummary: "WORKER_LOST"` and the project accepts a new run (`202 Accepted`).

### AC-8: End-to-End Unified Table & Column Lineage Graph (FR-10, FR-11)
- **Given** an end-to-end pipeline: PostgreSQL `public.orders` → Sync Pipeline `orders_sync` → ClickHouse `analytics.raw_orders` → `dbt` source `raw.raw_orders` → `dbt` model `stg_orders` (`SELECT id AS order_id, amount_cents / 100.0 AS amount_usd FROM ...`) → `dbt` model `fct_sales` → BI Dataset `Sales DS` → Metric `Total USD` (`SUM(amount_usd)`) → Chart `Revenue Bar` → Dashboard `Exec Sales`
- **When** an `editor` calls `GET /api/v1/lineage/graph` and `GET /api/v1/lineage/columns?nodeId=<fctSalesNodeId>`
- **Then** the table lineage graph contains directed edges linking every hop from `source_table` (`public.orders`) to `dashboard` (`Exec Sales`), and column lineage traces `public.orders.amount_cents` → `analytics.raw_orders.amount_cents` (`direct`) → `stg_orders.amount_usd` (`derived`) → `Sales DS.amount_usd` → `Total USD` (`aggregated`) with `confidence: "verified"`.

### AC-9: BFS Impact Analysis Detecting Pinned Published Dashboards (FR-14)
- **Given** the pipeline in AC-8 where Dashboard `Exec Sales` is published at commit `C1` (referencing column `amount_usd`), and an `editor` later commits `C2` on `main` changing `Exec Sales` draft to drop `Revenue Bar` without republishing `Exec Sales`
- **When** the `editor` calls `GET /api/v1/lineage/impact?nodeId=<stgOrdersNodeId>&column=amount_usd&direction=downstream`
- **Then** BFS impact analysis still flags Dashboard `Exec Sales` with `severity: "critical"` and `pinnedCommitId: "<C1>"`, because live viewers of `Exec Sales` still depend on `amount_usd` at `C1`.

### AC-10: VCS-Tracked Dataset Contracts Preserving Existing Blob Hashes (FR-12)
- **Given** an existing Spec 01 workspace commit `C1` with Dataset `D1` (no `contract` field, blob hash `H1`)
- **When** Spec 02 migrations run and `D1` is re-serialized without a `contract`
- **Then** `D1`'s canonical JSON and SHA-256 blob hash equal `H1` byte-for-byte.
- **When** Alice commits `C2` adding `contract` (`columns: [{name: "order_id", expectedType: "int64", nullable: false, unique: true}, {name: "status", expectedType: "string", nullable: false, acceptedValues: ["paid", "refunded"]}]`) to `D1`, and Bob commits `C3` changing `order_id.unique` to `false`
- **Then** `GET /api/v1/commits/diff?from=C2&to=C3` emits the stable ID-keyed path `/contract/columns/order_id/unique` (`before: true`, `after: false`), and `GET /api/v1/blame?assetType=dataset&assetId=<D1>` attributes `/contract/columns/order_id/unique` to Bob at `C3`.

### AC-11: Warehouse-Executed SQL Data Contract Verification (FR-13)
- **Given** a ClickHouse table backing Dataset `D1` with 15,000 rows (exceeding legacy 50-row sampling), where row #14,999 has `status = 'chargeback'` and duplicate `order_id = 42`, and `D1` has the contract from AC-10
- **When** an `editor` calls `POST /api/v1/contracts/check` for `D1`
- **Then** Calma executes real read-only aggregate SQL against ClickHouse, returns `passed: false`, reports both `uniqueness_violation` on `order_id` (`violationCount: 1`) and `accepted_values_violation` on `status` (`violationCount: 1`), and persists the result in `contract_check_runs` (discovering violations at row #14,999 that a preview-sample check would miss).

### AC-12: Interactive `dbt & Lineage` SPA Studio & Playwright E2E (FR-15)
- **Given** an authenticated `editor` in Chromium at viewport `1280x720`
- **When** they open the `dbt & Lineage` tab, inspect runtime status, import or build a `dbt` project, click a `dbt_model` node in the lineage graph, and trigger **Run Impact Analysis** and **Check Contract**
- **Then** the UI renders the upstream/downstream lineage graph, column lineage drawer, contract check badge (`PASSED` / `VIOLATED`), and critical published-dashboard impact warnings with zero console errors.

### AC-13: Strict Viewer Role Prohibition on `dbt`, Lineage & Contracts (FR-16)
- **Given** an authenticated user with role `"viewer"`
- **When** they request `GET /api/v1/dbt/runtime`, `GET /api/v1/dbt-projects`, `POST /api/v1/dbt-projects/{id}/runs`, `GET /api/v1/lineage/graph`, `GET /api/v1/lineage/impact`, or `POST /api/v1/contracts/check`
- **Then** every endpoint responds with HTTP `403 Forbidden`, while published dashboard rendering (`POST /api/v1/dashboards/{id}/charts/{chartId}/data`) continues returning HTTP `200`.

### AC-14: A New Sync Target Appears Without a Connector Test (FR-10, FR-17)
- **Given** a tested ClickHouse connector and a new pipeline whose target table does not exist yet
- **When** the first sync succeeds
- **Then** the graph shows the target with `materializedInWarehouse: true`, an `editor` can commit a dataset that reads it, and tables with `is_queryable = false` keep that setting. If the refresh fails, the sync still ends as `success`.

### AC-15: Schedules on the Map (FR-18)
- **Given** a schedule that runs pipeline `orders_sync` and a dbt project
- **When** an `editor` calls `GET /api/v1/lineage/graph`
- **Then** the pipeline node and the model nodes of the project list the schedule. After the schedule is deleted, no node lists it.

### AC-16: Deleted Processes Leave the Map (FR-10)
- **Given** a graph with a pipeline and a dbt project
- **When** both are deleted
- **Then** neither they nor their edges are in the graph or in an impact result.

### AC-17: `SELECT *` Is Expanded or Marked (FR-11)
- **Given** a dataset with `SELECT * FROM analytics.orders`
- **When** the catalog knows the columns of `analytics.orders`
- **Then** every column has a `direct` edge. When the catalog does not know them, the dataset has `columnLineageStatus: "partial"` and no column edge.

---

## Edge Cases

- EC-1: **Uncompiled Jinja in `manifest.json` (`dbt parse` without `compile`):** When `compiled_code` is `null` and `raw_code` contains `{{ ref(...) }}` or `{% ... %}`, table-level lineage MUST still be built accurately from `manifest.json` `depends_on.nodes` (`confidence: "verified"`), while column-level lineage for that node MUST return `columnLineageStatus: "uncompiled"` instead of failing or emitting bogus regex guesses.
- EC-2: **Cyclic references in malformed external `manifest.json` or self-referencing SQL:** Both lineage graph construction and BFS impact traversal (`FR-14`) MUST maintain a `visited` set so a cycle (`A → B → A`) terminates deterministically in `O(V + E)` without infinite recursion or stack overflow.
- EC-3: **Zip-bomb / decompression bomb on `dbt` bundle upload:** Archive extraction (`FR-2`) MUST enforce both compressed upload ceiling (`CALMA_MAX_UPLOAD_BYTES`) and total uncompressed byte ceiling (`<= 250 MiB`) plus maximum entry count (`<= 5,000` files); exceeding either limit MUST abort extraction, clean up the temp directory, and return HTTP `413` (`BYTE_LIMIT_EXCEEDED`).
- EC-4: **`dbt test` failures during `dbt build` or `dbt test`:** When `dbt` exits non-zero because one or more data/schema tests failed (`status: "fail"` in `run_results.json`), the worker MUST STILL parse `manifest.json` and `run_results.json` before marking `dbt_runs.status = "failed"`, so users can see exactly which models succeeded and which tests failed in the UI.
- EC-5: **Concurrent `uv` virtualenv bootstrap race:** If two workers or a runtime check hit an uninitialized `CALMA_DATA_DIR/dbt-venv/` simultaneously, the advisory file lock (`dbt-venv.lock`) MUST serialize provisioning so the second caller waits cleanly rather than corrupting site-packages.
- EC-6: **Graceful server shutdown (`SIGTERM`) during an active `dbt` run:** Within `CALMA_SHUTDOWN_TIMEOUT_SECS`, the worker MUST terminate the active `dbt` child process group (`SIGTERM` → `SIGKILL`) and atomically update the interrupted `dbt_runs` row to `status = "failed"`, `error_summary = "SERVER_SHUTDOWN"` before closing SQLite WAL (`NFR-6`).
- EC-7: **User-initiated cancellation of `queued` vs `running` `dbt` run:** Calling `POST /api/v1/dbt-runs/:runId/cancel` on a `queued` run MUST immediately transition it to `status = "cancelled"` via atomic conditional `UPDATE`; calling it on a `running` run MUST signal the worker to kill the child process group and record `status = "cancelled"`. Calling cancel on an already terminal run (`success`, `failed`, `cancelled`) MUST return HTTP `409 Conflict`.
- EC-8: **Runaway `dbt --debug` log output:** If a `dbt` command writes 500 MiB to stdout/stderr, the streaming reader MUST discard bytes beyond the trailing `256 KiB` ring buffer (keeping a `[...truncated <N> bytes...]` prefix marker) without buffering the full stream in RAM (`NFR-3`).
- EC-9: **Target connector host revoked from `CALMA_CONNECTOR_HOST_ALLOWLIST` after project creation:** Re-checking the allowlist immediately before every `dbt` subprocess execution and contract check (`FR-6`, `FR-13`) MUST block execution with `VALIDATION_ERROR` / `FORBIDDEN` without opening a socket to the disallowed IP.
- EC-10: **`packages.yml` network access in offline / default mode:** `dbt` bundles containing `packages.yml` without vendored `dbt_packages/` MUST NOT implicitly run `dbt deps` over the internet; `dbt deps` runs only when `allowNetworkPackages = true` (`admin`-only flag) AND `CALMA_DBT_OFFLINE != true`, failing with an explicit `VALIDATION_ERROR` otherwise.
- EC-11: **Empty table during Data Contract Check:** Running `POST /api/v1/contracts/check` against a 0-row table MUST pass `nullable`, `unique`, and `acceptedValues` checks (`rowCount: 0`, `violationCount: 0`) while still enforcing schema column existence, type compatibility, and `freshness.maxAgeSeconds` (a 0-row table with `timestampColumn` freshness requirement reports `freshness_violation: "no_rows"`).
- EC-12: **Dataset SQL referencing an unmaterialized `dbt` model:** Before the first `dbt run`, a BI Dataset referencing `analytics.fct_sales` MAY exist in `manifest.json` lineage (`dbt_model` → `dataset` matched by relation identifier) even while `data_source_tables` does not yet contain `fct_sales`; the lineage node MUST render with `materializedInWarehouse: false`. Only an `admin` can commit such a dataset; for an `editor` the SQL guard rejects a table that is not in the catalog.

---

## API Contracts

All Spec 02 routes reside under `/api/v1`, require authenticated `admin` or `editor` role (`viewer` receives `403 FORBIDDEN` per `FR-16`), enforce Spec 01 CSRF `Origin`/`Referer` checks on mutating verbs, and use the single `ApiError` envelope.

`ErrorCode` in `calma-core` gains four Spec 02 codes:
- `'DBT_RUNTIME_UNAVAILABLE'` (HTTP `503`)
- `'DBT_ALREADY_RUNNING'` (HTTP `409`)
- `'DBT_RUN_TIMEOUT'` (HTTP `408` / recorded in `dbt_runs`)
- `'UNSUPPORTED_DBT_ARTIFACT_VERSION'` (HTTP `400`)

### `dbt` Runtime & Project Management
- `GET /api/v1/dbt/runtime` → probe Python / `uv` / `dbt-core` & adapter readiness
- `GET /api/v1/dbt-projects` → list registered `dbt` projects
- `POST /api/v1/dbt-projects` → register a `dbt` project (`local_path` requires `admin`)
- `GET /api/v1/dbt-projects/:id` → project detail + latest run summary + node counts
- `PATCH /api/v1/dbt-projects/:id` → update target connector, schema, timeout, threads
- `DELETE /api/v1/dbt-projects/:id` → delete project (`409` if a run is `queued`/`running`)
- `POST /api/v1/dbt-projects/:id/bundle` (`multipart/form-data`: `file` `.tar.gz`/`.zip`) → upload/replace `managed_bundle` source
- `POST /api/v1/dbt-projects/:id/artifacts` (`multipart/form-data`: `manifest`, optional `runResults`) → direct artifact import (`FR-8`)
- `GET /api/v1/dbt-projects/:id/nodes` → parsed models, sources, seeds, snapshots, tests & columns
- `POST /api/v1/dbt-projects/:id/runs` (`?wait=true` optional) → enqueue `dbt` command (`202 Accepted`)
- `GET /api/v1/dbt-projects/:id/runs` → run history for project
- `GET /api/v1/dbt-runs/:runId` → full run detail including `logTail` (redacted) & per-node `nodeResults`
- `POST /api/v1/dbt-runs/:runId/cancel` → cancel `queued` or `running` execution

```typescript
type DbtSourceMode = 'managed_bundle' | 'local_path';
type DbtCommand = 'parse' | 'compile' | 'run' | 'test' | 'build' | 'seed' | 'artifact_import';
type DbtRunStatus = 'queued' | 'running' | 'success' | 'failed' | 'cancelled';

interface DbtRuntimeStatusDto {
  available: boolean;
  mode: 'preprovisioned_python' | 'managed_uv' | 'unavailable';
  offlineMode: boolean;
  pythonVersion: string | null;
  dbtCoreVersion: string | null;
  installedAdapters: ('postgres' | 'clickhouse')[];
  lastError: string | null;
}

interface CreateDbtProjectRequest {
  name: string;
  sourceMode: DbtSourceMode;
  localPath?: string;              // required when sourceMode === 'local_path' (admin only)
  targetConnectorId: string;       // must reference 'postgres' or 'clickhouse' connector
  targetSchema: string;
  threads?: number;                // 1..8, default 4
  timeoutSecs?: number;            // 1..3600, default 600
  allowNetworkPackages?: boolean;  // admin only, default false
}

interface DbtProjectDto {
  id: string;
  name: string;
  sourceMode: DbtSourceMode;
  localPath: string | null;
  bundleHash: string | null;
  dbtProjectName: string | null;   // parsed from dbt_project.yml `name`
  targetConnectorId: string;
  targetConnectorType: 'postgres' | 'clickhouse';
  targetSchema: string;
  threads: number;
  timeoutSecs: number;
  allowNetworkPackages: boolean;
  nodeCount: number;
  lastManifestAt: string | null;
  lastRunStatus: DbtRunStatus | null;
  createdAt: string;
  updatedAt: string;
}

interface TriggerDbtRunRequest {
  command: Exclude<DbtCommand, 'artifact_import'>;
  select?: string;
  exclude?: string;
  fullRefresh?: boolean;
  timeoutSecs?: number;
}

interface DbtNodeDto {
  uniqueId: string;
  resourceType: 'model' | 'source' | 'seed' | 'snapshot' | 'test';
  packageName: string;
  name: string;
  databaseName: string | null;
  schemaName: string;
  relationName: string;
  materialization: string | null;
  description: string | null;
  tags: string[];
  contractEnforced: boolean;
  dependsOn: string[];
  compiledSql: string | null;
  rawSql: string | null;
  columns: {
    name: string;
    dataType: string | null;
    description: string | null;
    notNull: boolean;
    unique: boolean;
    acceptedValues: string[] | null;
  }[];
  lastResult: {
    status: string;
    executionTimeMs: number;
    rowsAffected: number | null;
    failures: number | null;
    message: string | null;
  } | null;
}

interface DbtRunDetailDto {
  id: string;
  projectId: string;
  runSeq: number;
  command: DbtCommand;
  selectExpr: string | null;
  excludeExpr: string | null;
  fullRefresh: boolean;
  status: DbtRunStatus;
  modelsSucceeded: number;
  modelsFailed: number;
  testsPassed: number;
  testsFailed: number;
  logTail: string;
  errorSummary: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  createdAt: string;
  nodeResults: {
    uniqueId: string;
    resourceType: string;
    status: string;
    executionTimeMs: number;
    rowsAffected: number | null;
    failures: number | null;
    message: string | null;
  }[];
}
```

### Unified Lineage & BFS Impact Analysis
- `GET /api/v1/lineage/graph?focusNodeId=<id>&direction=<upstream|downstream|both>&maxDepth=<1..25>`
- `GET /api/v1/lineage/columns?nodeId=<id>&column=<name>`
- `GET /api/v1/lineage/impact?nodeId=<id>&column=<name>&direction=<downstream|upstream>&maxDepth=<1..25>`

```typescript
type LineageNodeKind =
  | 'source_table'
  | 'sync_pipeline'
  | 'warehouse_table'
  | 'dbt_source'
  | 'dbt_model'
  | 'dbt_test'
  | 'dataset'
  | 'metric'
  | 'chart'
  | 'dashboard';

interface LineageNodeDto {
  id: string;                      // deterministic canonical ID, e.g. "dbt_model:<projectId>:model.pkg.stg_orders" or "dashboard:<uuid>"
  kind: LineageNodeKind;
  name: string;
  qualifiedName: string;
  connectorId: string | null;
  dbtProjectId: string | null;
  materializedInWarehouse: boolean;
  isPublished: boolean;            // true for dashboards with non-null published_commit_id
  contractStatus: 'passed' | 'violated' | 'unchecked' | 'none';
  columnLineageStatus: 'verified' | 'partial' | 'uncompiled' | 'not_applicable'; // before M3c always 'not_applicable'
  schedules: { id: string; name: string; paused: boolean }[]; // FR-18, empty for other kinds
}

interface LineageEdgeDto {
  id: string;
  sourceNodeId: string;
  targetNodeId: string;
  edgeKind: 'syncs_to' | 'binds_table' | 'dbt_depends_on' | 'queries' | 'aggregates' | 'visualizes' | 'embeds';
  confidence: 'verified' | 'inferred';
}

interface LineageGraphResponse {
  nodes: LineageNodeDto[];
  edges: LineageEdgeDto[];
}

interface ColumnLineageEdgeDto {
  sourceNodeId: string;
  sourceColumn: string;
  targetNodeId: string;
  targetColumn: string;
  transformKind: 'direct' | 'derived' | 'aggregated' | 'filtered';
  confidence: 'verified' | 'inferred' | 'partial';
  expressionSnippet: string | null;
}

interface ColumnLineageResponse {
  nodeId: string;
  columnLineageStatus: 'verified' | 'partial' | 'uncompiled' | 'not_applicable';
  upstream: ColumnLineageEdgeDto[];
  downstream: ColumnLineageEdgeDto[];
}

interface ImpactAnalysisResponse {
  originNodeId: string;
  originColumn: string | null;
  direction: 'downstream' | 'upstream';
  summary: {
    criticalPublishedDashboards: number;
    highImpactAssets: number;
    infoAssets: number;
  };
  impacted: {
    nodeId: string;
    kind: LineageNodeKind;
    name: string;
    distance: number;
    severity: 'critical' | 'high' | 'info';
    impactedColumns: string[];
    pinnedCommitId: string | null; // populated when a published dashboard is impacted via its pinned snapshot
    reason: string;
  }[];
}
```

### Data Contracts (`DatasetDef` Extension & Warehouse Check Endpoints)
- `POST /api/v1/contracts/check` → execute live warehouse SQL contract validation
- `GET /api/v1/contracts/checks?targetType=<dataset|dbt_model>&targetId=<id>&limit=20` → list historical check runs

```typescript
interface ColumnContractDef {
  name: string;                    // stable key for canonical JSON diff/blame (/contract/columns/<name>/...)
  expectedType: 'boolean' | 'int64' | 'float64' | 'decimal' | 'string' | 'date' | 'timestamp' | 'uuid' | 'json';
  nullable: boolean;
  unique?: boolean;
  acceptedValues?: string[];
  description?: string;
}

interface DatasetContractDef {
  columns: ColumnContractDef[];
  freshness?: {
    timestampColumn: string;
    maxAgeSeconds: number;
  };
}

// Additive Spec 02 extension to Spec 01 DatasetDef (committed via POST /api/v1/commits):
interface DatasetDef {
  name: string;
  description?: string;
  connectorId: string;
  sql: string;
  contract?: DatasetContractDef;   // omitted => identical canonical JSON & SHA-256 blob hash to Spec 01
}

interface RunContractCheckRequest {
  targetType: 'dataset' | 'dbt_model';
  targetId: string;                // dataset UUID or "<dbtProjectId>:<uniqueId>"
}

interface ContractViolationDto {
  column: string | null;
  rule:
    | 'missing_column'
    | 'incompatible_type'
    | 'null_violation'
    | 'uniqueness_violation'
    | 'accepted_values_violation'
    | 'freshness_violation';
  expected: string;
  actual: string;
  violationCount: number;
}

interface ContractCheckRunDto {
  id: string;
  targetType: 'dataset' | 'dbt_model';
  targetId: string;
  passed: boolean;
  rowCountChecked: number;
  violations: ContractViolationDto[];
  elapsedMs: number;
  checkedBy: string;
  checkedAt: string;
}
```

---

## Data Models

Spec 02 adds migration `0004_spec02_dbt_lineage.sql` to `calma-store` without mutating or recreating any Spec 01 VCS tables (`asset_blobs`, `commit_tree_entries`, `workspace_asset_changes`).

### `dbt_projects`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL, UNIQUE |
| source_mode | TEXT | NOT NULL, CHECK (`source_mode IN ('managed_bundle','local_path')`) |
| local_path | TEXT | NULL (non-null iff `source_mode = 'local_path'`) |
| bundle_hash | TEXT | NULL (SHA-256 hex of active extracted bundle) |
| dbt_project_name | TEXT | NULL (parsed `name` from `dbt_project.yml`) |
| target_connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` |
| target_schema | TEXT | NOT NULL |
| threads | INTEGER | NOT NULL DEFAULT 4, CHECK (`threads BETWEEN 1 AND 8`) |
| timeout_secs | INTEGER | NOT NULL DEFAULT 600, CHECK (`timeout_secs BETWEEN 1 AND 3600`) |
| allow_network_packages | INTEGER | NOT NULL DEFAULT 0 |
| last_manifest_hash | TEXT | NULL (SHA-256 hex of active `manifest.json`) |
| last_manifest_at | TEXT | NULL (RFC 3339 UTC) |
| created_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |
| updated_at | TEXT | NOT NULL (RFC 3339 UTC) |

*(Index on `target_connector_id` backs the `409 Conflict` connector-delete guard in `FR-1`.)*

### `dbt_runs`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| project_id | TEXT | NOT NULL, REFERENCES `dbt_projects(id)` ON DELETE CASCADE |
| run_seq | INTEGER | NOT NULL (monotonic per project) |
| command | TEXT | NOT NULL, CHECK (`command IN ('parse','compile','run','test','build','seed','artifact_import')`) |
| select_expr | TEXT | NULL |
| exclude_expr | TEXT | NULL |
| full_refresh | INTEGER | NOT NULL DEFAULT 0 |
| timeout_secs | INTEGER | NOT NULL DEFAULT 600 |
| status | TEXT | NOT NULL, CHECK (`status IN ('queued','running','success','failed','cancelled')`) |
| cancel_requested | INTEGER | NOT NULL DEFAULT 0 |
| worker_id | TEXT | NULL |
| heartbeat_at | TEXT | NULL (RFC 3339 UTC; lease per `FR-9`) |
| models_succeeded | INTEGER | NOT NULL DEFAULT 0 |
| models_failed | INTEGER | NOT NULL DEFAULT 0 |
| tests_passed | INTEGER | NOT NULL DEFAULT 0 |
| tests_failed | INTEGER | NOT NULL DEFAULT 0 |
| log_tail | TEXT | NOT NULL DEFAULT '' (secret-redacted, capped at 256 KiB) |
| error_summary | TEXT | NULL (secret-redacted) |
| triggered_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| started_at | TEXT | NULL |
| finished_at | TEXT | NULL |
| created_at | TEXT | NOT NULL |

*(Unique constraint on `(project_id, run_seq)`. Partial unique index `idx_dbt_runs_one_active ON dbt_runs(project_id) WHERE status IN ('queued','running')` enforces at most one active run per project at the database level.)*

### `dbt_nodes` (Active Parsed `manifest.json` Snapshot per Project)
| Field | Type | Constraints |
|---|---|---|
| project_id | TEXT | NOT NULL, REFERENCES `dbt_projects(id)` ON DELETE CASCADE |
| unique_id | TEXT | NOT NULL (e.g. `model.pkg.stg_orders`, `source.pkg.raw.orders`) |
| resource_type | TEXT | NOT NULL, CHECK (`resource_type IN ('model','source','seed','snapshot','test')`) |
| package_name | TEXT | NOT NULL |
| name | TEXT | NOT NULL |
| database_name | TEXT | NULL |
| schema_name | TEXT | NOT NULL |
| relation_name | TEXT | NOT NULL (resolved table/view identifier) |
| materialization | TEXT | NULL (`view`, `table`, `incremental`, `ephemeral`, etc.) |
| description | TEXT | NULL |
| tags_json | TEXT | NOT NULL DEFAULT '[]' |
| contract_enforced | INTEGER | NOT NULL DEFAULT 0 |
| raw_sql | TEXT | NULL |
| compiled_sql | TEXT | NULL |
| depends_on_json | TEXT | NOT NULL DEFAULT '[]' (JSON array of upstream `unique_id`s) |
| updated_at | TEXT | NOT NULL |

*(Primary key `(project_id, unique_id)`. Index on `(project_id, schema_name, relation_name)` accelerates matching against `data_source_tables` and `DatasetDef.sql`.)*

### `dbt_node_columns`
| Field | Type | Constraints |
|---|---|---|
| project_id | TEXT | NOT NULL |
| unique_id | TEXT | NOT NULL |
| column_name | TEXT | NOT NULL |
| ordinal | INTEGER | NOT NULL |
| data_type | TEXT | NULL |
| description | TEXT | NULL |
| not_null | INTEGER | NOT NULL DEFAULT 0 |
| is_unique | INTEGER | NOT NULL DEFAULT 0 |
| accepted_values_json | TEXT | NULL (JSON string array when constrained) |

*(Primary key `(project_id, unique_id, column_name)`, foreign key `(project_id, unique_id)` REFERENCES `dbt_nodes(project_id, unique_id)` ON DELETE CASCADE.)*

### `dbt_run_node_results`
| Field | Type | Constraints |
|---|---|---|
| run_id | TEXT | NOT NULL, REFERENCES `dbt_runs(id)` ON DELETE CASCADE |
| unique_id | TEXT | NOT NULL |
| resource_type | TEXT | NOT NULL |
| status | TEXT | NOT NULL (`success`, `pass`, `warn`, `error`, `fail`, `skipped`) |
| execution_time_ms | INTEGER | NOT NULL DEFAULT 0 |
| rows_affected | INTEGER | NULL |
| failures | INTEGER | NULL |
| message | TEXT | NULL (secret-redacted) |

*(Primary key `(run_id, unique_id)`.)*

### `contract_check_runs`
| Field | Type | Constraints |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| target_type | TEXT | NOT NULL, CHECK (`target_type IN ('dataset','dbt_model')`) |
| target_id | TEXT | NOT NULL |
| commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` (populated for `dataset` checks) |
| dbt_run_id | TEXT | NULL, REFERENCES `dbt_runs(id)` ON DELETE SET NULL |
| passed | INTEGER | NOT NULL |
| row_count_checked | INTEGER | NOT NULL DEFAULT 0 |
| violations_json | TEXT | NOT NULL (JSON array of `ContractViolationDto`) |
| elapsed_ms | INTEGER | NOT NULL |
| checked_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| checked_at | TEXT | NOT NULL (RFC 3339 UTC) |

*(Index on `(target_type, target_id, checked_at DESC)` backs fast lookup of latest contract status for lineage node badges in `FR-10`.)*

---

## Out of Scope

- OS-8: **Lineage of older commits** — the graph shows `HEAD`; pinned dashboards are covered by impact analysis (`FR-14`).
- OS-1: **Cron scheduling, automatic retries with exponential backoff, backfill windows, and cross-asset DAG orchestration** — deferred to Spec 03 (`calma-dag`), which will invoke `calma-dbt` as a task adapter alongside `sync` and `dashboard refresh` tasks (Roadmap Proposal P1).
- OS-2: **`dbt` Python models (`models/*.py`) and Jupyter/Arrow IPC Python execution** — explicitly rejected in Spec 02 bundle validation (`FR-2`) and deferred to Spec 04 (`calma-ml`), where isolated kernel governance and timeouts are specified.
- OS-3: **Custom Rust Jinja compiler or `dbt-core` replacement** — per Roadmap Non-Goals and Decision Q4, Calma runs real `dbt-core` adapters via Python/`uv` and parses standard `manifest.json`/`run_results.json` artifacts.
- OS-4: **Multi-branch `dbt` environments, Merge Request contract gates, and bidirectional Git repository cloning/pushing** — deferred to Spec 06 (`Branching, 3-Way Merge & Git YAML`); Spec 02 ingests `dbt` projects via archive upload, governed `local_path`, or CI artifact upload.
- OS-5: **Live WebSocket/SSE log streaming during `dbt` execution** — Spec 02 exposes bounded `logTail` polling via `GET /api/v1/dbt-runs/:runId`; live SSE/WebSocket log streaming lands uniformly for all orchestrated jobs in Spec 03.
- OS-6: **`dbt` Adapters beyond `dbt-postgres` and `dbt-clickhouse`** — Snowflake, BigQuery, Redshift, DuckDB, and Spark adapters are excluded until their corresponding Calma connectors are in scope.
- OS-7: **Full browser-based multi-file `dbt` IDE / Git code editor** — Spec 02 displays read-only `raw_sql` and `compiled_sql` inside the SPA studio; authoring multi-file `dbt` repositories remains in the user's local editor/Git workflow uploaded as bundles or mounted under `CALMA_DBT_PROJECTS_ROOT`.
