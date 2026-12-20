# Calma — Master Architecture Design & 6-Spec Roadmap

- **Author:** rasridho06 (with Antigravity)
- **Date:** 2026-12-19 (Approved: 2026-12-20)
- **Status:** Approved — Revision 3 (owner decisions & SDLC gates locked)
- **Reviewers:** rasridho06
- **License:** Apache-2.0
- **Source Reference:** `lentera-bi-platform-source/` (retained read-only as UI/domain reference until parity is achieved)

---

## 1. Intent & Why

Today, teams piece together separate tools to move data from OLTP databases to OLAP warehouses, transform it with `dbt`, train ML models in notebooks, schedule pipelines in Airflow, and visualize metrics in BI tools like Superset/Tableau/Power BI. Existing BI tools also lack strong collaborative history: users cannot reliably undo/redo edits or trace who changed a chart, dashboard, or metric with Git-like commits, diffs, blame, and rollback.

An audit of `lentera_business_intelligence` (`lentera-bi-platform-source/`, 2026-12-19; vulnerability counts come from that session's `npm audit` run and MUST be re-measured before they are quoted outside this document) surfaced concrete reasons for a clean Rust rebuild rather than incremental patching:

- **Security vulnerabilities:** `npm audit --json` reported **29 vulnerabilities** (4 Critical, 13 High, 12 Moderate), including `next@^16.1.1` (27 advisories, including CVSS 9.0 RCE `GHSA-p293-qw3h-jr36`), `next-auth@^4.24.11` (homoglyph email bypass), `vite`, `cross-spawn`, `prisma`, `sharp`, and `zod@<4.6.6`.
- **Stubbed security primitives:** `src/lib/auth.ts` falls back to a single hardcoded admin (`admin@lentera.io` / `admin123`), and `src/lib/crypto.ts` returns literal `'****'` for both `encrypt()` and `decrypt()`.
- **Simulated core features:** Only HTTP ClickHouse queries execute against a real database; Postgres/MySQL/Snowflake/BigQuery connector tests return mock `demo-*` tables; CSV/TSV/JSON ingestion is in-memory PapaParse capped at 50,000 rows; `dbt` is only a string label; Python transforms are stored as text and sent as raw SQL to ClickHouse; the scheduler hardcodes `nextRunAt = now + 1h` without DAG or cron parsing; and `MergeRequest` sets `status = 'merged'` without merging state.
- **Unresolved license metadata:** `package.json` omits `"license"`, producing 52 unknown-project-license conflicts under strict auditing.

**Calma** (Quenya: *lamp, light*) rebuilds the platform in Rust as a **Zero-Simulation, single-binary, all-in-one data & change-safe BI platform**.

---

## 2. Goals, Non-Goals, and Anti-Goals

### Goals
- Unify **OLTP↔OLAP sync** (batch/incremental and streaming CDC), **`dbt` transformation**, **SQL+Python ML notebooks**, **DAG orchestration**, and **Git-tracked BI dashboards** inside one modular Rust platform.
- Ship a **single self-hosted binary** (`calma`) with **zero Node.js, JVM, Kafka, or Airflow runtime required** for core operation (Spec 01, 03, 05, 06).
- **Honest exception:** `dbt` (Spec 02) and notebooks/ML (Spec 04) need a Python runtime. Calma manages it through `uv`: the binary bootstraps a pinned `uv` and Python into `CALMA_DATA_DIR` on first use. Air-gapped installs MUST be able to point at a pre-provisioned interpreter and wheelhouse (`CALMA_PYTHON`, `CALMA_UV_FIND_LINKS`). The core platform MUST keep working when Python is absent; only `dbt` and notebook features are disabled, with an explicit error.
- Enforce **Zero Simulation**: every connector, sync job, `dbt` run, ML kernel, DAG run, and merge executes against real systems or fails explicitly with actionable errors.
- Provide **Dual-Layer Change Safety** on BI assets: instant in-editor Undo/Redo (`Ctrl+Z`/`Ctrl+Y`) plus immutable workspace-level commits, diffs, blame, rollback, branches, and 3-way structural merge.

### Non-Goals (Out of Scope for Initial Rebuild)
- Replacing `dbt-core` with a custom Jinja/SQL dialect inside Rust.
- Multi-tenant SaaS billing, cloud-provider IAM, or Kubernetes operator packaging during Specs 01–06.
- Building a full Git server inside Calma (Calma uses its own immutable commit graph; external Git sync is YAML export/import in Spec 06).
- Embedding a pure-Rust WASM frontend framework (`Leptos`/`Dioxus`) that lacks mature charting, SQL editing, and drag-and-drop ecosystems.

### Anti-Goals (Failure Modes Even If Code Compiles)
- Any hardcoded default credentials, mock connector responses, or silent no-op encryption (`****`).
- Storing or exposing decrypted database passwords in browser payloads, logs, or revision snapshots.
- Allowing unverified edits to silently overwrite dashboard/metric history without an attributable commit record.
- Shipping a bloated multi-service docker-compose stack as the mandatory way to run Calma locally.

---

## 3. Approaches Considered

| Decision Area | Option A (Chosen) | Option B (Rejected) | Why Chosen |
|---|---|---|---|
| **Topology** | Single-binary modular monolith with `--role all\|api\|worker` | Multi-service microservices + Kafka/Redis from Day 1 | Lowest operational friction for self-hosted teams; Cargo crates keep clean boundaries for future horizontal scaling. |
| **Backend + UI Split** | 100% Rust backend (`axum` + Arrow) + static Vite/React 19 SPA embedded via `rust-embed` | Pure-Rust WASM UI (`Leptos`/`Dioxus`) | Eliminates Node.js/Next.js CVEs at runtime while retaining mature charting (ECharts), SQL editor (CodeMirror 6), DAG graph (ReactFlow), and drag-and-drop grid libraries. |
| **Embedded OLAP / File Engine** | Pure-Rust Apache DataFusion + Parquet/CSV (DuckDB optional future backend) | Mandatory embedded DuckDB C++ linkage from Day 1 | Keeps Rust compile times fast and pure-Rust with native Arrow IPC interoperability; DuckDB remains a documented backend option if full dialect/XLSX needs arise. |
| **`dbt` Integration** | Managed `dbt-core` subprocess via `uv` + native Rust `manifest.json`/`run_results.json` parser | Custom Rust SQL/Jinja clone | Guarantees 100% compatibility with real `dbt` macros, packages, and adapters (`dbt-clickhouse`, `dbt-postgres`). |
| **ML / Notebook** | Built-in `.ipynb`-compatible SQL+Python multi-cell notebook UI, executed by a standard **Jupyter kernel (`ipykernel`) over the Jupyter messaging protocol** in an isolated `uv` venv, + Arrow IPC handoff + lightweight Model Registry | Embedded JupyterLab iframe or non-interactive `.py` editor | Gives seamless SQL→DataFrame handoff and first-class DAG scheduling/commit linkage. Reusing `ipykernel` avoids writing a custom Python execution protocol. Note: crossing the Rust→Python process boundary is *not* zero-copy. Arrow IPC files are memory-mapped and read without row-by-row deserialization, but bytes are written once. |
| **Version Control Granularity** | Workspace-level atomic commits & branches + 3-way structural JSON merge | Per-dashboard branches (legacy model) | Metrics, datasets, charts, and dashboards change together; workspace commits keep schema and visual changes atomic. |

---

## 4. Target Workspace Layout (`calma/`)

```text
calma/
├── Cargo.toml                  # Rust workspace root (Apache-2.0)
├── LICENSE                     # Apache-2.0
├── crates/
│   ├── calma-core/             # Domain types, errors, config, redaction, crypto (AES-256-GCM)
│   ├── calma-store/            # Repository traits + SQLite (sqlx, WAL) implementation & migrations
│   ├── calma-auth/             # argon2id password hashing, opaque server-side cookie sessions, RBAC guards
│   ├── calma-query/            # Read-only SQL guard + PostgreSQL, ClickHouse, DataFusion adapters
│   ├── calma-sync/             # Arrow RecordBatch batch/incremental sync (+ CDC pgoutput in Spec 05)
│   ├── calma-vcs/              # Immutable commits, structural JSON diff, blame, rollback (+ branch/merge in Spec 06)
│   ├── calma-dbt/              # (Spec 02) Managed uv dbt-core runner + manifest/run_results parser
│   ├── calma-dag/              # (Spec 03) Asset-aware cron DAG orchestrator, retry, backfill, logs
│   ├── calma-ml/               # (Spec 04) Arrow IPC Python kernel manager + Model Registry
│   ├── calma-api/              # Axum HTTP routers, middleware, OpenAPI-aligned DTOs
│   └── calma-cli/              # Single binary `calma` (`serve`, `--role`, bootstrap admin) + rust-embed SPA
└── web/                        # Vite + React 19 + TypeScript + Tailwind 4 + shadcn/ui (build-time only)
    └── dist/                   # Static output embedded into `calma` binary
```

---

## 5. 6-Spec Roadmap & SDLC Gates

Every spec MUST follow the full SDLC & `/spec-driven-workflow` lifecycle (`spec_validator.py --strict` score ≥ 80 → owner approval → `test_extractor.py` failing stubs → TDD implementation → automated CI gates + `cargo audit` → backup & graceful-shutdown operational verification) before sign-off. Per owner decision **Option A** (2026-12-20), detailed specs for Specs 02–06 are authored after Spec 01 completes.

```mermaid
flowchart LR
    S1["Spec 01: Foundation & Vertical Slice"] --> S2["Spec 02: dbt Runner & Lineage"]
    S1 --> S3["Spec 03: DAG Orchestrator"]
    S2 --> S4["Spec 04: Notebooks & ML Registry"]
    S3 --> S4
    S1 --> S5["Spec 05: Streaming CDC (pgoutput)"]
    S1 --> S6["Spec 06: Branching, 3-Way Merge & Git YAML"]
```

| Spec | Scope | Key Deliverables |
|---|---|---|
| **Spec 01** | **Foundation & End-to-End Vertical Slice** | Cargo workspace, SQLite WAL store + `calma backup` (`VACUUM INTO`), `argon2id` auth/RBAC, `AES-256-GCM` secret encryption, fail-closed production `CALMA_MASTER_KEY` & `CALMA_CONNECTOR_HOST_ALLOWLIST`, embedded Vite/React shell, real PostgreSQL 16 + ClickHouse 24.8 LTS (HTTP(S) `ArrowStream`) + multi-table CSV/Parquet connectors, read-only SQL query plane (`editor`/`admin`), Arrow batch/incremental sync (`PostgreSQL → ClickHouse` `ReplacingMergeTree(_calma_version, _calma_is_deleted)`), async single-host SQLite run queue, Dataset/Metric/Chart/Dashboard builders with **dashboard-pinned** publishing, **Undo/Redo + content-addressed Workspace Commit/Diff/Blame/Rollback**, CI/CD & dev `docker-compose.dev.yml` for DBeaver inspection. Delivered in milestones M1–M4 (see `2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`). |
| **Spec 02** | **`dbt` Integration & Unified Lineage** | Managed `uv` `dbt-core` runner, native Rust parser for `manifest.json` & `run_results.json`, column/table lineage graph, BFS impact analysis, contract checks. |
| **Spec 03** | **Asset-Aware DAG Orchestrator** | Native Rust cron scheduler depending directly on Spec 01 (`sync` and `dashboard refresh` tasks first; `dbt` and `ML` task adapters plug in as Spec 02 and Spec 04 land), retries with exponential backoff, per-job locking, backfill, live SSE/WebSocket logs. |
| **Spec 04** | **SQL + Python Notebooks & ML Registry** | `.ipynb`-compatible multi-cell UI on `ipykernel`, Apache Arrow IPC (memory-mapped) handoff from OLAP SQL to Python (`uv` isolated venv), execution timeouts, lightweight Model Registry (`.joblib`/`.onnx`/`.pkl` artifacts — `.pkl`/`.joblib` loading executes arbitrary code, so only artifacts produced by Calma runs are loadable, metrics, params linked to commit & DAG run). |
| **Spec 05** | **Streaming CDC Sync Engine** | PostgreSQL Logical Replication (`pgoutput` + persistent LSN checkpoint), *at-least-once* streaming Arrow batches, idempotent ClickHouse `ReplacingMergeTree` sink with delete markers (`_calma_is_deleted`, reserved in Spec 01), lag monitoring, and a **replication-slot WAL retention guard** (alert, then optionally drop the slot when retained WAL exceeds a limit). |
| **Spec 06** | **Branching, 3-Way Merge & Git Export** | Workspace-level branches, Merge Requests, 3-way structural JSON diff/merge with per-field conflict resolution UI, semantic contract impact gate, bidirectional YAML export for external Git. |

---

## 6. Settled Architectural Decisions (Q1–Q17)

| ID | Decision | Value |
|---|---|---|
| Q1 | Deployment topology | Single-binary modular monolith with `--role` flag |
| Q2 | Rust vs Frontend boundary | 100% Rust backend/engine + embedded static React/TS SPA |
| Q3 | Sync engine | Native Rust Arrow Sync Engine (Postgres ↔ ClickHouse & DataFusion/Parquet) |
| Q4 | `dbt` strategy | Managed `dbt-core` via `uv` + native Rust `manifest.json`/`run_results.json` parser |
| Q5 | ML / Notebook | Built-in `.ipynb` SQL+Python multi-cell notebook + Arrow IPC + `uv` venv |
| Q6 | Orchestrator | Native Rust Asset-Aware DAG Orchestrator |
| Q7 | Undo/Redo & Git-like VCS | Dual-layer: draft Undo/Redo patch stack + immutable Commit/Branch/Blame/Merge |
| Q8 | Transition & honesty rule | Parallel `calma/` workspace + strict **Zero Simulation** policy |
| Q9 | Product name | **Calma** (Quenya: *lamp, light*; available on `crates.io` as of 2026-12-19) |
| Q10 | Metadata DB & local OLAP | SQLite (`sqlx`, WAL) with repo traits + pure-Rust Apache DataFusion/Parquet |
| Q11 | Auth & secrets | Multi-user `argon2id` + opaque server-side session token in `HttpOnly` cookie (revocable; no JWT) + RBAC + `AES-256-GCM` (`CALMA_MASTER_KEY`, `key_id` per ciphertext) |
| Q12 | Embedded SPA stack | Vite + React 19 + TypeScript + Tailwind 4 + shadcn/ui + ECharts + CodeMirror 6 + ReactFlow + drag-and-drop grid |
| Q13 | Sync semantics | Batch incremental cursor + schema evolution; CDC `pgoutput` LSN *at-least-once* idempotent upsert |
| Q14 | ML governance | Isolated `uv` venv per workspace (Spec 01–06: one workspace per instance) + built-in lightweight Model Registry |
| Q15 | VCS granularity | Workspace-level atomic commits/branches + 3-way structural JSON merge + YAML export |
| Q16 | Execution order | Spec 01 first (M1–M4); Specs 02–06 authored after Spec 01 completes (Option A), with Spec 02 & Spec 03 unblocked in parallel after Spec 01 (Proposal P1) |
| Q17 | License, folder, language | `Apache-2.0`, `calma/` subfolder, English UI/API/code (Bahasa Indonesia discussion) |

---

## 7. Top Risks & Mitigations

| Risk | Where | Mitigation |
|---|---|---|
| Spec 01 scope is large enough to stall before anything is verifiable | Spec 01 | Milestones M1–M4 with AC exit gates (Spec 01 v2 "Delivery Milestones") |
| Read-only SQL guard bypass through side-effecting functions (`url()`, `file()`, `pg_read_file()`) or connector SSRF | Spec 01 | Spec 01 v2 FR-10a defense in depth + host allowlist |
| An inactive logical replication slot retains WAL and fills the **source** PostgreSQL disk | Spec 05 | WAL retention guard, lag alerting, documented `max_slot_wal_keep_size` recommendation |
| A custom notebook frontend + kernel manager is a product of its own | Spec 04 | Reuse `ipykernel` + Jupyter messaging; Calma builds only the cell UI and the Arrow handoff |
| Python/`uv` runtime contradicts "single binary" for `dbt`/ML | Spec 02, 04 | Managed bootstrap + air-gapped override; core works without Python (Goals) |
| Changing the ClickHouse engine later needs table recreation | Spec 01 → 05 | Pinned ClickHouse 24.8 LTS in `calma/ci/versions.toml`; Spec 01 M3 creates two-argument `ReplacingMergeTree(_calma_version, _calma_is_deleted)` from day one |

## 8. Locked Owner Decisions (2026-12-20)

- **Spec 02–06 authoring schedule:** **Option A** — write Specs 02–06 after Spec 01 completes.
- **Proposal P1 (Approved):** Spec 03 depends only on Spec 01 (`sync` and `dashboard refresh` task types first; `dbt` and `notebook` tasks plug in when Spec 02 and Spec 04 land), allowing Spec 02 and Spec 03 to proceed in parallel.
- **Pinned container matrix (`calma/ci/versions.toml`):** PostgreSQL 16 (`postgres:16-alpine`) and ClickHouse 24.8 LTS (`clickhouse/clickhouse-server:24.8`), mirrored in dev-only `calma/docker-compose.dev.yml` for local DBeaver inspection alongside `calma.db` (SQLite WAL).
- **Production host allowlist:** `CALMA_CONNECTOR_HOST_ALLOWLIST` is mandatory (fail-closed startup) when `CALMA_ENV=production`.
- **End-to-end SDLC gate:** CI/CD workflow, online SQLite backup (`calma backup`), and graceful shutdown are part of Spec 01 (`NFR-11`, `AC-1`).

## 9. Builder-Left Details (Explicitly Delegated)
- Exact CSS theme tokens, icon pairings, and responsive breakpoints (reuse visual language from `lentera-bi-platform-source/src/components/ui/`).
- Internal Rust module organization within each crate as long as crate boundaries and public traits hold.
- Choice of `dnd-kit` vs `react-grid-layout` for the dashboard canvas grid, provided layout persists deterministically as canonical JSON for structural diffs.
- ClickHouse `ArrowStream` HTTP(S) client implementation details via `reqwest` (`rustls`).
- Exact SQLite polling interval for `--role worker` async sync execution (default ≤ 2 s recommended).
