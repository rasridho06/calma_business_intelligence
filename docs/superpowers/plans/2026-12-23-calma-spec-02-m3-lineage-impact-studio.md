# Calma Spec 02 — Milestone M3 (Unified Lineage, BFS Impact & SPA Studio) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development or superpowers:executing-plans. Steps use checkbox (`- [ ]`) syntax.

**Goal:** `GET /api/v1/lineage/{graph,columns,impact}` plus the `dbt & Lineage` SPA tab (`FR-10`, `FR-11`, `FR-14`, `FR-15`, `FR-16`; exit gate `AC-8`, `AC-9`, `AC-12`, `AC-13`; `EC-1`, `EC-2`, `EC-12`).

**Spec:** `docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md`

**Architecture** (design choices made in this plan, not mandated by the spec):
- Lineage is computed on read from existing tables. No new migration: the spec's Data Models define no lineage table, and recompute satisfies FR-8 "rebuild lineage edges". Add a cache only if the NFR-2 timing test (< 200 ms p95 at 1,000 nodes / 3,000 edges) fails.
- Code goes in `calma-dbt/src/lineage/` (`calma-dbt` already depends on `calma-bi`, `calma-store`, `calma-connector`). Add `sqlparser = { workspace = true }`.
- `graph.rs` and `columns.rs` are pure functions over an in-memory input struct; only `load.rs` touches the store.
- SPA graph is hand-written SVG (layer = longest path from a source). No new npm dependency.

## Global Constraints

- No regex SQL guessing and no manual edges (FR-10, EC-1).
- Every traversal keeps a `visited` set (EC-2).
- All `/api/v1/lineage/*`: admin/editor only, viewer gets 403 (FR-16).
- API tests go in the existing `calma-api/tests/spec02_api_tests.rs` / `spec02_container_tests.rs`; no new test binaries.
- Run local Cargo commands serially (`jobs = 2`).

## Review Focus

1. `SELECT *` column expansion (`fct_sales` in AC-8): needs the upstream column list. Unknown list means `partial`, never `verified`.
2. Identifier normalisation: PostgreSQL folds unquoted identifiers to lowercase, ClickHouse is case-sensitive.
3. Same `schema.table` on two connectors must stay two nodes; match always includes `connector_id`.
4. Pinned trees (AC-9): build from each `published_commit_id` tree, not from HEAD blobs with the same asset ID.
5. Column impact through `filterSql` / JOIN / WHERE references (`transformKind: filtered`), not just projections.

---

### Task 0: Gate — make M1/M2 green first (blocks M3, spec "Delivery Milestones")

**Files:** `calma-api/tests/spec02_container_tests.rs`, `calma-core/src/config.rs`, `calma-dbt/src/{runner,worker,bundle,contracts}.rs`, `calma-api/src/routes/dbt.rs`, `calma-store/src/sqlite.rs`

- [ ] CI AC-3: `GET /api/v1/connectors` returns a top-level array (`routes/connectors.rs:207`); the test reads `conn_list["connectors"]` (`spec02_container_tests.rs:720`). Use `conn_list.as_array()`. Assertions after this line have never run in CI.
- [ ] Triage the findings of the 2026-12-23 review of PR #14. Each fix needs a regression test that fails on the old code:
  - `CALMA_DATA_DIR` default stays relative while the child cwd is the project dir: absolutize in config.
  - ClickHouse profile writes `database` and `schema` (`runner.rs`): omit `database`; test with `targetSchema` != connector database.
  - Password readable through Jinja `env_var()`: rename to `DBT_ENV_SECRET_…`, reject `{{`/`{%` in profile values. This changes the variable name written in FR-6/AC-4, so amend the spec (owner approval).
  - Redact manifest fields (`raw_sql`, `compiled_sql`, descriptions) before persisting (NFR-1).
  - ClickHouse `Date`/`DateTime` contract checks: reproduce on a real container first (reviewer read source only). Blocks the AC-12 badge.
  - Accept PAX global header (`git archive` tarballs).
  - Re-check active runs and re-read the project after the upload body, before the directory swap.
  - Always `SIGKILL` the process group after the grace wait.
  - Delete the run directory after artifact ingestion.
  - Count `unit_test` as test, exclude `operation` from model totals.
- [ ] Exit: CI 5/5 green on the PR head.

### Task 1: Table lineage graph (FR-10, EC-2, EC-12)

**Files:** create `calma-dbt/src/lineage/{mod,load,graph}.rs`, `calma-dbt/tests/m3_lineage_tests.rs`; modify `calma-dbt/src/lib.rs`, `Cargo.toml`, and `calma-bi/src/compiler.rs` (expose table references).

**Produces:** `LineageInput`, `LineageGraph { nodes, edges }` (DTOs exactly as spec "Unified Lineage"), `build_graph(&LineageInput) -> LineageGraph`.

Node IDs: `source_table:<connectorId>:<schema>.<name>`, `warehouse_table:<connectorId>:<schema>.<name>`, `sync_pipeline:<id>`, `dbt_{source,model,test}:<projectId>:<uniqueId>`, `dataset|metric|chart|dashboard:<uuid>`.

- [ ] Failing tests: all five FR-10 edge rules; same table name on two connectors; cycle A→B→A terminates; unmaterialised model gives `materializedInWarehouse: false` with a `dbt_model → dataset` edge.
- [ ] `referenced_table_names` (`compiler.rs:613`) is private, returns bare lowercase names and only reads the first query. Add a public variant returning `(Option<schema>, table)`; CTE aliases must not become tables. Unparsable SQL produces no edge and marks the node `partial`.
- [ ] Implement, run `cargo test -p calma-dbt --test m3_lineage_tests`, clippy, commit.

### Task 2: Column lineage (FR-11, EC-1)

**Files:** create `calma-dbt/src/lineage/columns.rs`.

**Produces:** `column_edges(&LineageInput, &LineageGraph) -> (Vec<ColumnEdge>, HashMap<NodeId, ColumnStatus>)`, processed in topological order so `SELECT *` can use upstream columns.

- [ ] Failing tests: sync mapping with `exclude_columns`; alias (`direct`), `amount_cents / 100.0 AS amount_usd` (`derived`), `SUM(amount_usd)` (`aggregated`), WHERE/JOIN reference (`filtered`); CTE, subquery, join with qualified names; `SELECT *` with known and unknown upstream; `raw_sql` with `{{` and no `compiled_sql` gives `uncompiled` with zero column edges.
- [ ] Implement with `sqlparser` AST for dbt SQL, `DatasetDef.sql`, `MetricDef.expression`/`filter_sql`, `ChartDef.dimension_columns`/`time_column`. Ambiguous unqualified column in a join gives `partial`.
- [ ] Test, clippy, commit.

### Task 3: BFS impact over HEAD and pinned trees (FR-14, EC-2)

**Files:** create `calma-dbt/src/lineage/impact.rs`; modify `load.rs`; `calma-store` only if no existing method returns a commit's assets.

**Produces:** `impact(head: &Lineage, pinned: &[(CommitId, DashboardId, Lineage)], origin, column, direction, max_depth) -> ImpactAnalysisResponse`.

- [ ] Failing tests: AC-9 (chart removed in HEAD, still `critical` with `pinnedCommitId = C1`); order by distance then node ID (deterministic); `maxDepth` bounds; column filter skips dashboards that do not use the column; severity table of FR-14; cycle.
- [ ] Load each pinned tree (`published_commit_id`) together with that commit's datasets, metrics and charts; group by commit ID so a shared commit is parsed once.
- [ ] Where column lineage is `uncompiled`/`partial`, fall back to table-level impact and say so in `reason` (over-report rather than miss).
- [ ] Test, clippy, commit.

### Task 4: API routes + acceptance tests (AC-8, AC-9, AC-13, NFR-2)

**Files:** create `calma-api/src/routes/lineage.rs`; modify `routes/mod.rs`, `spec02_api_tests.rs`, `spec02_container_tests.rs`.

- [ ] `GET /v1/lineage/graph?focusNodeId&direction&maxDepth`, `/columns?nodeId&column`, `/impact?nodeId&column&direction&maxDepth`. Invalid `maxDepth` (outside 1..25) → 400, unknown node → 404.
- [ ] `ac_13_…`: every endpoint listed in AC-13 returns 403 for viewer; published chart data still 200.
- [ ] `ac_08_…` / `ac_09_…` in the container tests with real sync + real `dbt build` (NFR-7).
- [ ] Timing test: 1,000 nodes / 3,000 edges, graph and impact < 200 ms (release-mode measurement; record the number).

### Task 5: SPA `dbt & Lineage` tab (FR-15, AC-12)

**Files:** create `calma/web/src/{DbtLineagePanel,LineageGraph}.tsx`, `calma/web/e2e/calma-spec02-lineage.spec.ts`, `calma/web/test/lineageLayout.test.ts`; modify `App.tsx` (tab union at `App.tsx:422`), `api.ts`.

- [ ] Layout function with unit test (layers, cycle does not hang).
- [ ] Panel: runtime banner, project create, bundle/artifact upload, command trigger, run log + node results (poll every 2 s until terminal).
- [ ] Graph: click node → column drawer, **Run Impact Analysis**, **Check Contract** (`PASSED`/`VIOLATED`); critical dashboards highlighted.
- [ ] Playwright at 1280x720: import a fixture `manifest.json` (the `browser-e2e` job installs no Python or warehouse in the steps read), so the contract check target must be a `local_file` dataset. Assert zero console errors.
- [ ] `npm run typecheck && npm run test:unit && npm run test:e2e`, commit.

### Task 6: Whole-branch review and PR

- [ ] Review M3 diff, fix Critical/Important, push, CI 5/5, update PR #14 description.

## Out of scope

Persisted lineage cache, graph library, drag/zoom editing, live log streaming (OS-5).
