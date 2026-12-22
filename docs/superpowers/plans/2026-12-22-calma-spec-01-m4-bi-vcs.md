# Calma Spec 01 — Milestone M4 (BI Authoring & VCS) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship Milestone M4 — the final milestone of Calma Spec 01 — delivering virtual Datasets, Metrics, ECharts Charts, and Dashboards with dashboard-pinned draft/published isolation, a `>= 50`-step client-side Undo/Redo editor stack, content-addressed immutable workspace commits on `main` (RFC 8785 JCS canonical JSON, disjoint fast-forward vs `409 HEAD_MOVED`, structural JSON-pointer diff, field-level blame, full/partial rollback), `calma bench` (`500` assets / `2,000` commits `< 200 ms` p95), and real-container + Playwright E2E verification.

**Architecture:** A focused new crate `calma-bi` owns pure BI & VCS domain logic: asset definitions (`DatasetDef`, `MetricDef`, `ChartDef`, `DashboardDef`), RFC 8785 JCS canonicalization & SHA-256 content addressing, stable-ID structural JSON diff & newest-to-oldest field blame, candidate-tree reference-integrity checks (`EC-7`), `ReplacingMergeTree` missing-`FINAL`/`argMax` warnings (`FR-11`), and the thin SQL dialect compiler (`Postgres`, `ClickHouse`, `LocalFile` DataFusion) paired with `calma_connector::sqlguard` (`FR-10a.5`). `calma-connector` gains wire-level `execute_parameterized` across all three engines so runtime dashboard filters never use raw string interpolation. `calma-store` adds migration `0003_m4_bi_vcs.sql` (`workspace_branches`, `workspace_commits`, `asset_blobs`, `commit_tree_entries`, `workspace_asset_changes`, `datasets`, `metrics`, `charts`, and full `dashboards` rebuild) and `WorkspaceRepo`. `calma-api` replaces the last M1 `501` stubs with `/api/v1/workspace`, `/api/v1/dashboards*`, `/api/v1/datasets/:id/preview`, `/api/v1/charts/:id/data`, `/api/v1/commits*`, and `/api/v1/blame`; `calma-cli` adds `calma bench seed` / `calma bench run`; `calma/web` adds tree-shaken Apache ECharts, BI Studio with Undo/Redo, VCS drawer, and the published viewer experience.

**Tech Stack:** Rust stable (2021 edition), `axum 0.8`, `tokio 1`, `sqlx 0.9` (`sqlite` + `postgres`), `datafusion 56`, `sqlparser 0.63`, `reqwest 0.12` (`rustls-tls`), `sha2` / `hex`, `testcontainers 0.29` (`postgres:16-alpine` & `clickhouse/clickhouse-server:24.8`), Vite 8 + React 19 + TypeScript 5.9 + `echarts ^6.1.0` (Apache-2.0), Playwright E2E (`1280×720`).

**Spec:**
- Approved Spec (EN): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`
- Approved Spec (ID): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.id.md`
- M4 Scope: **FR-6 (Dataset ref guard), FR-10a.5, FR-11 (Dataset `FINAL` warning), FR-14, FR-15, FR-16, FR-17, FR-18**, **EC-3, EC-7**, **NFR-2, NFR-4, NFR-7, NFR-8, NFR-9, NFR-10, NFR-11**, **OS-13**
- M4 Exit Gate: **AC-4 (full), AC-10, AC-11, AC-12, AC-15**, and **NFR-2** (`< 200 ms` p95 at 500 assets / 2,000 commits)

## Global Constraints

- **All BI writes go through VCS (`FR-14`, `FR-17`)**: There are zero separate CRUD write endpoints for `dataset`, `metric`, `chart`, or `dashboard`. Every create, update, delete, and rollback appends an immutable commit on branch `main` via `POST /api/v1/commits` or `POST /api/v1/commits/:id/rollback`. Connectors and secrets are excluded from VCS (`NFR-1`).
- **Dashboard-pinned publishing (`FR-15`, `AC-10`, `AC-15`)**: Only `dashboards` carry `published_commit_id`. `viewer` calls to `GET /api/v1/dashboards`, `GET /api/v1/workspace`, and `POST /api/v1/dashboards/:id/charts/:chartId/data` MUST resolve the dashboard **and every chart, metric, and dataset it references** strictly from `commit_tree_entries` + `asset_blobs` at that dashboard's `published_commit_id` — never from `HEAD`.
- **Canonical JSON & content addressing (`FR-17`, `AC-12`)**: `asset_blobs` are keyed by SHA-256 hex of RFC 8785 JCS canonical JSON (UTF-16 code-unit key sort, no insignificant whitespace). `DashboardDef.layout` is canonicalized and diff/blame-addressed by `chartId` (`/layout/<chartId>/w`), and `DashboardDef.filters` by `id` (`/filters/<id>/operator`). `workspace_commits.content_hash` is SHA-256 hex of sorted `(asset_type, asset_id, blob_hash)` lines (`"<asset_type>:<asset_id>:<blob_hash>\n"`).
- **Optimistic concurrency with disjoint fast-forward (`FR-17`, `EC-3`, `AC-15`)**: Inside `BEGIN IMMEDIATE`, a commit succeeds iff for every mutated asset `mutation.base_blob_hash` matches that asset's current blob hash in `HEAD` (`None` for `create`, `Some(hash)` for `update`/`delete`). Stale `parentCommitId` touching disjoint assets fast-forwards cleanly (new commit's `parent_commit_id` becomes current `HEAD`); overlapping edits fail with `409 HEAD_MOVED` returning `headCommitId` and conflicting asset IDs.
- **Composed SQL guard & zero filter interpolation (`FR-10a.5`, `FR-14`, `AC-13`, `NFR-4`)**: Dataset `sql`, Metric `expression`/`filterSql`, and composed chart SQL MUST pass `calma_connector::sqlguard` at commit time AND again before every preview/chart execution. Runtime filter values MUST bind via engine parameters (`$1` in Postgres/DataFusion, `{calma_pN:Type}` + `param_calma_pN` in ClickHouse) — never string concatenation. Query caps clamp to `timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520`.
- **Control-plane latency bound (`NFR-2`, `NFR-10`)**: `GET /api/v1/workspace`, `GET /api/v1/dashboards`, `GET /api/v1/commits`, `GET /api/v1/commits/diff`, and `GET /api/v1/blame` MUST respond in `< 200 ms` p95 on SQLite WAL seeded via `calma bench seed --assets 500 --commits 2000`.
- **Apache-2.0 & zero simulation (`NFR-7`, `NFR-9`)**: Only permissive (`Apache-2.0` / `MIT`) dependencies (`echarts ^6.1.0` is `Apache-2.0`); real-container AC tests run against pinned `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8` from `calma/ci/versions.toml`.
- **Single-instance Cargo builds on constrained hosts**: Run local `cargo` commands one at a time with `-j 1`; run `cd calma/web && npm run build` before `cargo build -p calma-cli` / Playwright E2E so `rust-embed` packs fresh static assets.

## Review Focus

1. **Unattached chart probing & HEAD title leak through published dashboard endpoints (`FR-15`, `AC-10`, `AC-15`)**: Calling `POST /api/v1/dashboards/:id/charts/:chartId/data` with a `chartId` that exists in the commit tree (or in `HEAD`) but is **not** present in that dashboard's pinned `DashboardDef.layout` MUST return `404 NotFound`; and when commit `C2` renames a published dashboard in `HEAD` without republishing, `GET /api/v1/dashboards` for a `viewer` MUST still return `C1`'s title from `asset_blobs`, not `dashboards.name` from `HEAD` (tested in Task 4).
2. **Deleting or rolling back a referenced asset or published dashboard (`EC-7`, `FR-6`, `FR-15`)**: Deleting a Dataset still referenced by a live Metric/Chart, deleting a Metric referenced by a Chart, deleting a Chart referenced in a Dashboard `layout`, partial-rolling-back an asset so a live dependent's reference breaks, deleting a currently published Dashboard without unpublishing first, or deleting a Connector referenced by a Dataset (in `HEAD` or any published dashboard's pinned commit) MUST return `409 Conflict` listing the blocking IDs in `error.details` (tested in Tasks 2 & 4).
3. **PostgreSQL typed filter parameter OID coercion (`FR-14`, `AC-10`)**: Binding a JSON string like `"2026-12-01"` as `TEXT` (`OID 25`) against a PostgreSQL `DATE`, `TIMESTAMPTZ`, or `UUID` column fails in PG with `operator does not exist: date >= text`. The compiler/executor MUST resolve the target column's discovered type from `known_tables` when available (parsing `NaiveDate` / `DateTime<Utc>` / `NaiveDateTime` / `Uuid` with `400 VALIDATION_ERROR` on bad input) while still binding plain `TEXT`/`INT8`/`FLOAT8`/`BOOL` cleanly (tested in Tasks 3 & 6).
4. **Widget reorder churn in canonical JSON, diff & blame (`FR-17`, `AC-12`)**: Reordering elements in `DashboardDef.layout` or `DashboardDef.filters` without changing their fields MUST produce the exact same canonical JSON & `blob_hash`, emit zero field diffs, and keep existing field blame intact; mutating one widget's width MUST produce `/layout/<chartId>/w` rather than positional `/layout/1/w` (tested in Task 2).
5. **500-asset × 2,000-commit tree copy & blame scaling on SQLite WAL (`NFR-2`, `NFR-10`)**: Inserting 500 `commit_tree_entries` rows one-by-one per commit or scanning full commit history during `GET /api/v1/blame` will breach `< 200 ms` p95. `SqliteStore` MUST copy unchanged parent tree entries via a single set-based `INSERT INTO commit_tree_entries ... SELECT` inside the commit transaction, and blame MUST walk `workspace_asset_changes` newest-to-oldest using `(asset_type, asset_id, commit_id)` and stop once all current leaf paths are attributed (tested in Tasks 1, 2 & 5).

## File Map

```text
calma/Cargo.toml                                                # Task 2: add crates/calma-bi to workspace
calma/crates/calma-store/migrations/0003_m4_bi_vcs.sql          # Task 1: VCS + BI HEAD materialization schema
calma/crates/calma-store/src/{models.rs,traits.rs,sqlite.rs,lib.rs} # Task 1: WorkspaceRepo & models
calma/crates/calma-store/tests/vcs_store_tests.rs               # Task 1: atomic commits, HEAD_MOVED, fast-forward, publish
calma/crates/calma-api/tests/m1_api_tests.rs                    # Task 1 & 4: align dashboards fixture + full AC-4
calma/crates/calma-bi/                                          # Task 2 & 3: new crate — BI & VCS domain engine
  Cargo.toml
  src/lib.rs
  src/error.rs                                                  # BiError -> ApiError mapping
  src/models.rs                                                 # AssetType, DatasetDef, MetricDef, ChartDef, DashboardDef
  src/canonical.rs                                              # RFC 8785 JCS canonical JSON + SHA-256 blob & tree hash
  src/diff_blame.rs                                             # Stable-ID structural diff, newest-to-oldest blame, rollback planner
  src/integrity.rs                                              # EC-7 candidate-tree reference graph & FR-11 FINAL warning detector
  src/compiler.rs                                               # Task 3: thin SQL dialect compiler + sqlguard composition
calma/crates/calma-connector/src/{engine.rs,lib.rs,postgres.rs,clickhouse.rs,local_file.rs} # Task 3: QueryParam & execute_parameterized
calma/crates/calma-api/Cargo.toml                               # Task 4: depend on calma-bi
calma/crates/calma-api/src/routes/workspace.rs                  # Task 4: GET /workspace, POST /datasets/:id/preview, POST /charts/:id/data
calma/crates/calma-api/src/routes/vcs.rs                        # Task 4: /commits, /commits/diff, /blame, /commits/:id/rollback
calma/crates/calma-api/src/routes/dashboards.rs                 # Task 4: GET /dashboards, publish/unpublish, published chart data
calma/crates/calma-api/src/routes/{connectors.rs,mod.rs}        # Task 4: connector delete Dataset 409 + route wiring (remove rbac_stubs.rs)
calma/crates/calma-api/tests/m4_api_tests.rs                    # Task 4: non-Docker AC-4/10/12/13/15 + EC-3/EC-7 + FR-6/FR-11 tests
calma/crates/calma-cli/Cargo.toml                               # Task 5: depend on calma-bi
calma/crates/calma-cli/src/{cli.rs,main.rs,bench.rs}            # Task 5: calma bench seed & calma bench run (NFR-2 / NFR-10)
calma/crates/calma-cli/tests/m4_bench_tests.rs                  # Task 5: CLI benchmark & p95 < 200 ms assertion
calma/crates/calma-api/tests/m4_container_tests.rs              # Task 6: real PG 16 + CH 24.8 end-to-end vertical slice tests
.github/workflows/ci.yml                                        # Task 6: run m4_container_tests in container-tests job
calma/web/package.json                                          # Task 7: add echarts ^6.1.0
calma/web/src/api.ts                                            # Task 7: BI & VCS TypeScript DTOs and client functions
calma/web/src/undoRedo.ts                                       # Task 7: >=50-step Undo/Redo stack with drag/resize coalescing
calma/web/src/EChartCard.tsx                                    # Task 7: tree-shaken ECharts + table + KPI renderer
calma/web/src/BiStudioPanel.tsx                                 # Task 7: Datasets/Metrics/Charts/Dashboards authoring + Undo/Redo
calma/web/src/VcsDrawer.tsx                                     # Task 7: Commit/History/Diff/Blame/Rollback drawer
calma/web/src/PublishedDashboardsView.tsx                       # Task 7: Viewer & published dashboard interactive view
calma/web/src/App.tsx                                           # Task 7: role-aware navigation (Viewer Dashboards + Editor BI Studio)
calma/web/e2e/calma-m4-bi-vcs.spec.ts                           # Task 7: Playwright E2E for AC-4/10/11/12/15 at 1280x720
calma/README.md                                                 # Task 7: Spec 01 M4 BI/VCS & calma bench operator docs
```

---

### Task 1: SQLite Schema (`0003_m4_bi_vcs.sql`) & `WorkspaceRepo` in `calma-store`

**Files:**
- Create: `calma/crates/calma-store/migrations/0003_m4_bi_vcs.sql`
- Modify: `calma/crates/calma-store/src/models.rs`
- Modify: `calma/crates/calma-store/src/traits.rs`
- Modify: `calma/crates/calma-store/src/sqlite.rs`
- Modify: `calma/crates/calma-store/src/lib.rs`
- Modify: `calma/crates/calma-api/tests/m1_api_tests.rs`
- Test: `calma/crates/calma-store/tests/vcs_store_tests.rs`

**Interfaces:**
- Consumes: `SqliteStore`, `UserRepo`, `ConnectorRepo`, `ApiError`, `ErrorCode` (`HeadMoved`, `Conflict`, `NotFound`, `ValidationError`).
- Produces:
  - Models in `calma-store`:
    - `AssetKind` (`Dataset`, `Metric`, `Chart`, `Dashboard` — `as_str()` / `FromStr`: `"dataset" | "metric" | "chart" | "dashboard"`)
    - `ChangeAction` (`Create`, `Update`, `Delete` — `"create" | "update" | "delete"`)
    - `AssetBlobRecord { hash: String, asset_type: AssetKind, canonical_json: String }`
    - `TreeEntry { asset_type: AssetKind, asset_id: String, blob_hash: String }`
    - `PreparedAssetChange { asset_type: AssetKind, asset_id: String, action: ChangeAction, base_blob_hash: Option<String>, after_blob: Option<AssetBlobRecord>, head_name: Option<String>, connector_id: Option<String> }`
    - `NewWorkspaceCommit { id: String, branch: String, expected_parent_commit_id: Option<String>, author_id: String, message: String, created_at: String, changes: Vec<PreparedAssetChange> }`
    - `AssetChangeSummary { asset_type: AssetKind, asset_id: String, action: ChangeAction }`
    - `WorkspaceCommitRecord { id: String, branch: String, parent_commit_id: Option<String>, author_id: String, author_email: String, message: String, content_hash: String, changed_assets: Vec<AssetChangeSummary>, created_at: String }`
    - `AssetChangeHistoryRow { commit_id: String, author_email: String, message: String, created_at: String, action: ChangeAction, before_canonical_json: Option<String>, after_canonical_json: Option<String> }`
    - `MaterializedAssetRow { id: String, asset_type: AssetKind, name: String, definition_json: String, blob_hash: String, head_commit_id: String, published_commit_id: Option<String>, updated_by: String, updated_at: String }`
  - Helper function `compute_tree_content_hash(entries: &[TreeEntry]) -> String`: sorts entries by `(asset_type.as_str(), asset_id.as_str())`, hashes `"<asset_type>:<asset_id>:<blob_hash>\n"` per entry with SHA-256 hex (empty slice → SHA-256 of `""`).
  - Trait `WorkspaceRepo`:
    - `get_branch_head(&self, branch: &str) -> Result<Option<String>, ApiError>`
    - `append_workspace_commit(&self, req: &NewWorkspaceCommit) -> Result<WorkspaceCommitRecord, ApiError>`
    - `get_workspace_commit(&self, commit_id: &str) -> Result<Option<WorkspaceCommitRecord>, ApiError>`
    - `list_workspace_commits(&self, branch: &str, limit: i64, cursor_commit_id: Option<&str>) -> Result<Vec<WorkspaceCommitRecord>, ApiError>`
    - `list_commit_tree(&self, commit_id: &str) -> Result<Vec<TreeEntry>, ApiError>`
    - `get_commit_blobs(&self, commit_id: &str) -> Result<Vec<(TreeEntry, String)>, ApiError>`
    - `get_blobs_by_hashes(&self, hashes: &[String]) -> Result<Vec<AssetBlobRecord>, ApiError>`
    - `list_asset_change_history(&self, asset_type: AssetKind, asset_id: &str, up_to_commit_id: Option<&str>) -> Result<Vec<AssetChangeHistoryRow>, ApiError>`
    - `list_head_assets(&self) -> Result<Vec<MaterializedAssetRow>, ApiError>`
    - `get_head_asset(&self, asset_type: AssetKind, id: &str) -> Result<Option<MaterializedAssetRow>, ApiError>`
    - `set_dashboard_published_commit(&self, dashboard_id: &str, commit_id: Option<&str>, updated_at: &str) -> Result<Option<MaterializedAssetRow>, ApiError>`
    - `list_published_dashboard_rows(&self) -> Result<Vec<MaterializedAssetRow>, ApiError>`
    - `list_datasets_referencing_connector(&self, connector_id: &str) -> Result<Vec<String>, ApiError>`

- [ ] **Step 1: Write failing store tests in `calma/crates/calma-store/tests/vcs_store_tests.rs`**

Cover:
1. Initial `main` branch exists with `head_commit_id == None`; first commit `C1` creates dataset + metric + chart + dashboard, populates `asset_blobs`, `commit_tree_entries`, `workspace_asset_changes`, HEAD materialization tables, and deterministic `content_hash`.
2. Disjoint concurrent commits (`AC-15`, `EC-3`): two callers both start from `expected_parent_commit_id = Some(C1)`; caller A updates `chart-a` (`C2`), caller B updates `chart-b` (`base_blob_hash` matches `C1`/`C2`) → caller B fast-forwards as `C3` with `parent_commit_id == Some(C2)`!
3. Overlapping concurrent commit (`EC-3`): caller C starts from `C1` and updates `chart-a` with stale `base_blob_hash` → returns `409 HEAD_MOVED` with `details["headCommitId"] == C3` and `details["conflictingAssetIds"] == ["chart-a"]`.
4. Deleting an asset removes it from HEAD materialization & `C4`'s tree while keeping its `asset_blobs` intact so `get_commit_blobs(&c1.id)` still resolves it (`FR-17`); attempting to delete a dashboard whose `published_commit_id IS NOT NULL` returns `409 Conflict` (Review Focus #2); updating a published dashboard preserves its existing `published_commit_id`.
5. Cursor pagination on `list_workspace_commits("main", 2, Some(&cursor))`, `list_asset_change_history` newest-to-oldest order, and `list_datasets_referencing_connector` covering both HEAD `datasets` and datasets inside any published dashboard's pinned commit tree (Review Focus #2).

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-store --test vcs_store_tests -j 1`
Expected: FAIL (compile error: `WorkspaceRepo` and VCS models do not exist yet)

- [ ] **Step 3: Create `calma/crates/calma-store/migrations/0003_m4_bi_vcs.sql`**

Create:
- `workspace_branches` (seeded with `INSERT OR IGNORE INTO workspace_branches (name, head_commit_id, updated_at) VALUES ('main', NULL, '1970-01-01T00:00:00.000Z')`)
- `workspace_commits` (`seq INTEGER` monotonic or indexed `(branch, rowid DESC)` for deterministic O(1) cursor pagination even when two commits share a millisecond timestamp!)
- `asset_blobs`
- `commit_tree_entries` (`PRIMARY KEY (commit_id, asset_type, asset_id)`)
- `workspace_asset_changes` with `idx_workspace_asset_changes_asset ON workspace_asset_changes (asset_type, asset_id, commit_id)` and `idx_workspace_asset_changes_commit ON workspace_asset_changes (commit_id)`
- `datasets` (including `connector_id TEXT NOT NULL REFERENCES connectors(id)` indexed for fast `FR-6` lookup alongside the Spec 01 columns `id, name, definition_json, blob_hash, head_commit_id, updated_by, updated_at`), `metrics`, `charts`, and rebuild `dashboards` (`DROP TABLE IF EXISTS dashboards; CREATE TABLE dashboards (...)` with `published_commit_id TEXT NULL REFERENCES workspace_commits(id)`).

- [ ] **Step 4: Implement `WorkspaceRepo` in `calma-store` and update `m1_api_tests.rs` dashboard fixture**

Key details:
- In `SqliteStore::append_workspace_commit`: run inside `BEGIN IMMEDIATE`; verify `expected_parent_commit_id` (must be `None` when `head_commit_id` is `None`; when `head_commit_id` is `Some(h)`, `expected_parent_commit_id` must be `Some(p)` where `p` exists in `workspace_commits` on the same branch, else `400 VALIDATION_ERROR`); verify every change's `base_blob_hash` against current `HEAD`'s `commit_tree_entries`, collecting all mismatches into `409 HEAD_MOVED`; reject deleting a dashboard whose `dashboards.published_commit_id IS NOT NULL` with `409 Conflict`; copy unchanged parent tree entries via one `INSERT INTO commit_tree_entries (commit_id, asset_type, asset_id, blob_hash) SELECT ?, asset_type, asset_id, blob_hash FROM commit_tree_entries WHERE commit_id = ?` followed by targeted `INSERT OR REPLACE` / `DELETE` for the mutated assets (Review Focus #5), then compute `content_hash` over the new commit's sorted `commit_tree_entries` and update `workspace_commits.content_hash`, HEAD materialization tables, and `workspace_branches.head_commit_id`.
- Update `DashboardReadRepo::list_published_dashboards` in `sqlite.rs` to join `dashboards.published_commit_id` → `commit_tree_entries` (`asset_type = 'dashboard' AND asset_id = dashboards.id`) → `asset_blobs` and extract `"title"` from `canonical_json` (falling back to `dashboards.name`) so published listings never leak draft `HEAD` renames (`AC-10`, Review Focus #1).
- Update `calma/crates/calma-api/tests/m1_api_tests.rs` (`ac_04_viewer_rbac_enforcement`, lines 627–636) to seed `d1` (published) and `d2` (draft) via `WorkspaceRepo::append_workspace_commit` + `set_dashboard_published_commit` so `m1_api_tests` passes against the full `dashboards` foreign-key schema.

- [ ] **Step 5: Run tests & clippy to verify Task 1 passes**

Run: `cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-store -p calma-api --test m1_api_tests -j 1`
Expected: PASS (`vcs_store_tests`, `sqlite_store_tests`, `sync_store_tests`, and `m1_api_tests` all green)

- [ ] **Step 6: Commit**

```bash
git add calma/crates/calma-store calma/crates/calma-api/tests/m1_api_tests.rs
git commit -m "feat(calma): M4 task 1 — BI/VCS SQLite schema and WorkspaceRepo"
```

---

### Task 2: `calma-bi` Crate — Asset Models, RFC 8785 Canonical JSON, Structural Diff, Blame & Reference Integrity

**Files:**
- Modify: `calma/Cargo.toml`
- Create: `calma/crates/calma-bi/Cargo.toml`
- Create: `calma/crates/calma-bi/src/lib.rs`
- Create: `calma/crates/calma-bi/src/error.rs`
- Create: `calma/crates/calma-bi/src/models.rs`
- Create: `calma/crates/calma-bi/src/canonical.rs`
- Create: `calma/crates/calma-bi/src/diff_blame.rs`
- Create: `calma/crates/calma-bi/src/integrity.rs`

**Interfaces:**
- Consumes: `calma-core` (`ApiError`, `ErrorCode`), `calma-store` (`AssetKind`, `ChangeAction`, `AssetBlobRecord`, `TreeEntry`, `AssetChangeHistoryRow`, `SyncPipeline`), `sqlparser 0.63`, `sha2`, `hex`, `serde`, `serde_json`.
- Produces:
  - `BiError` (`Validation(String)`, `NotFound(String)`, `Conflict { message: String, details: serde_json::Value }`, `HeadMoved { message: String, details: serde_json::Value }`, `NotReadOnly(String)`, `Forbidden(String)`, `Engine(ApiError)`, `Store(ApiError)`) with `From<BiError> for ApiError`.
  - Spec DTOs (`#[serde(rename_all = "camelCase")]`):
    - `TimeGrain` (`Hour`, `Day`, `Week`, `Month`, `Quarter`, `Year`)
    - `ChartType` (`Bar`, `Line`, `Area`, `Pie`, `Scatter`, `Table`, `Kpi`)
    - `FilterOperator` (`Eq`, `In`, `Gte`, `Lte`, `Between`)
    - `SortDirection` (`Asc`, `Desc`), `SortSpec { column: String, direction: SortDirection }`
    - `DatasetDef { name: String, description: Option<String>, connector_id: String, sql: String }`
    - `MetricDef { name: String, description: Option<String>, dataset_id: String, expression: String, default_time_grain: Option<TimeGrain>, filter_sql: Option<String> }`
    - `ChartDef { name: String, description: Option<String>, dataset_id: String, chart_type: ChartType, metric_ids: Vec<String>, dimension_columns: Vec<String>, time_column: Option<String>, time_grain: Option<TimeGrain>, limit: Option<u64>, sort: Option<Vec<SortSpec>>, echarts_options: Option<serde_json::Map<String, serde_json::Value>> }`
    - `DashboardLayoutItem { chart_id: String, x: i32, y: i32, w: i32, h: i32 }`
    - `DashboardFilterDef { id: String, column: String, operator: FilterOperator, default_value: Option<serde_json::Value> }`
    - `DashboardDef { title: String, description: Option<String>, layout: Vec<DashboardLayoutItem>, filters: Vec<DashboardFilterDef> }`
    - `AssetPayload` enum wrapping the 4 definitions (`validate_and_normalize(&self) -> Result<NormalizedAsset, BiError>`).
  - Canonicalization (`canonical.rs`):
    - `to_jcs_string(value: &serde_json::Value) -> Result<String, BiError>` (RFC 8785 UTF-16 key ordering, rejects non-finite floats, normalizes `-0.0` to `0`)
    - `canonicalize_asset(asset_type: AssetKind, raw_payload: &serde_json::Value) -> Result<(AssetPayload, AssetBlobRecord), BiError>` (validates identifiers/bounds, rejects duplicate `layout[].chartId` or `filters[].id`, sorts `DashboardDef.layout` by `chart_id` and `DashboardDef.filters` by `id` before JCS serialization so widget array reordering produces identical `canonical_json` & SHA-256 `hash` — Review Focus #4).
  - Diff, Blame & Rollback (`diff_blame.rs`):
    - `FieldDiff { path: String, before: serde_json::Value, after: serde_json::Value }`
    - `AssetDiffEntry { asset_type: AssetKind, asset_id: String, change_kind: DiffChangeKind, field_diffs: Vec<FieldDiff> }`
    - `compute_structural_diff(from_blobs: &[(TreeEntry, String)], to_blobs: &[(TreeEntry, String)]) -> Result<Vec<AssetDiffEntry>, BiError>` (skips identical `blob_hash` in O(1); projects `/layout` keyed by `<chartId>` and `/filters` keyed by `<id>` with RFC 6901 pointer escaping so edits emit `/layout/<chartId>/w`)
    - `BlameField { path: String, commit_id: String, author_email: String, message: String, updated_at: String }`
    - `compute_field_blame(asset_type: AssetKind, current_canonical_json: &str, history_newest_first: &[AssetChangeHistoryRow]) -> Result<Vec<BlameField>, BiError>` (extracts current stable-ID leaf paths, walks newest-to-oldest, attributes each path to the newest change where `before_leaf != after_leaf`, stops early once all leaves are resolved — Review Focus #5)
    - `AssetTarget { asset_type: AssetKind, asset_id: String }`
    - `plan_rollback_mutations(head_blobs: &[(TreeEntry, String)], target_blobs: &[(TreeEntry, String)], targets: Option<&[AssetTarget]>) -> Result<Vec<PlannedRollbackChange>, BiError>`
  - Integrity & Warnings (`integrity.rs`):
    - `validate_workspace_integrity(assets: &HashMap<(AssetKind, String), AssetPayload>, existing_connector_ids: &HashSet<String>) -> Result<(), BiError>` (`EC-7` — checks Dataset→Connector, Metric→Dataset, Chart→Dataset + every `metricIds` exists and shares `chart.dataset_id`, Dashboard→every `layout[].chartId` exists, plus static explicit `SELECT` alias checks when Dataset SQL has non-wildcard projection; returns `BiError::Conflict` listing `blockingDependents` when references break — Review Focus #2)
    - `detect_replacing_merge_tree_warnings(dataset: &DatasetDef, pipelines: &[SyncPipeline]) -> Vec<String>` (`FR-11` — warns when `dataset.connector_id == pipeline.target_connector_id` and `dataset.sql` references `pipeline.target_table` without `FINAL` or `argMax`).

- [ ] **Step 1: Scaffold `calma-bi` crate in `calma/Cargo.toml` and write failing unit tests across `canonical.rs`, `diff_blame.rs`, and `integrity.rs`**

Pin with unit tests:
1. RFC 8785 JCS key sorting (including non-ASCII UTF-16 order), `-0.0` normalization, duplicate `chartId`/`filter.id` rejection, and widget reorder invariance (`layout: [A, B]` vs `layout: [B, A]` yields identical `blob_hash` and zero `FieldDiff`s — Review Focus #4).
2. `compute_structural_diff` emits `/layout/chart-b/w` (`before: 6, after: 12`), `/expression` (`before: "SUM(price)", after: "SUM(net_price)"`), and `added` / `removed` / `modified` entries (`AC-12`).
3. `compute_field_blame` attributes untouched fields to Alice (`C1`), edited fields to Bob (`C2`), and stops walking history once all leaf paths are attributed (`AC-12`, Review Focus #5).
4. `plan_rollback_mutations` plans partial rollback of `metric:gmv` back to `C1` while preserving `dashboard:sales` at `C2` (`AC-12`), and full workspace rollback including deleting assets added after `C1`.
5. `validate_workspace_integrity` returns `BiError::Conflict` (`409`) listing exact dependent IDs when deleting a referenced Dataset/Metric/Chart or rolling back a Dataset/Chart so references break (`EC-7`, Review Focus #2).
6. `detect_replacing_merge_tree_warnings` warns on `SELECT id, amount FROM raw_orders` targeting a sync pipeline's ClickHouse table, and clears the warning when `FINAL` (`FROM raw_orders FINAL`) or `argMax(amount, _calma_version)` is present (`FR-11`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd calma && cargo test -p calma-bi -j 1`
Expected: FAIL (unimplemented functions / failing assertions)

- [ ] **Step 3: Implement `error.rs`, `models.rs`, `canonical.rs`, `diff_blame.rs`, `integrity.rs`, and `lib.rs`**

Keep each file focused (`< 400` lines of production code per module) with zero `.unwrap()` in non-test code.

- [ ] **Step 4: Run tests & clippy to verify Task 2 passes**

Run: `cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-bi -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/Cargo.toml calma/Cargo.lock calma/crates/calma-bi
git commit -m "feat(calma): M4 task 2 — calma-bi canonical JCS, diff, blame, and integrity"
```

---

### Task 3: Parameterized Query Execution in `calma-connector` & Thin SQL Dialect Compiler in `calma-bi`

**Files:**
- Modify: `calma/crates/calma-connector/src/engine.rs`
- Modify: `calma/crates/calma-connector/src/postgres.rs`
- Modify: `calma/crates/calma-connector/src/clickhouse.rs`
- Modify: `calma/crates/calma-connector/src/local_file.rs`
- Modify: `calma/crates/calma-connector/src/lib.rs`
- Create: `calma/crates/calma-bi/src/compiler.rs`
- Modify: `calma/crates/calma-bi/src/lib.rs`

**Interfaces:**
- Consumes: `ConnectorEngine`, `EngineContext`, `QueryOutcome`, `QueryCaps`, `SqlDialect`, `guard`, `guard_expression`, `DiscoveredTable`, `DatasetDef`, `MetricDef`, `ChartDef`, `DashboardFilterDef`.
- Produces:
  - In `calma-connector`:
    - `QueryParam` enum: `Text(String)`, `Int64(i64)`, `Float64(f64)`, `Bool(bool)`, `Date(chrono::NaiveDate)`, `Timestamp(chrono::NaiveDateTime)`, `Timestamptz(chrono::DateTime<chrono::Utc>)`, `Uuid(uuid::Uuid)`.
    - `ConnectorEngine::execute_parameterized(&self, ctx: &EngineContext<'_>, sql: &str, params: &[QueryParam], caps: &QueryCaps) -> EngineResult<QueryOutcome>` implemented across:
      - `PostgresEngine`: binds `$1..$N` onto `sqlx::query(sql)` in `BEGIN TRANSACTION READ ONLY`
      - `ClickHouseEngine`: sends `param_calma_p0=<val>`, `param_calma_p1=<val>` HTTP query parameters matching `{calma_p0:Type}` placeholders with `readonly=2`
      - `LocalFileEngine`: converts `QueryParam`s to DataFusion `ScalarValue`s (`Utf8`, `Int64`, `Float64`, `Boolean`, `Date32`, `TimestampMicrosecond`) and binds `$1..$N` via `df.with_param_values(scalars)`
  - In `calma-bi::compiler`:
    - `RuntimeFilterInput { filter_id: String, value: serde_json::Value }`
    - `CompiledChartQuery { sql: String, params: Vec<QueryParam> }`
    - `validate_asset_sql_at_commit(asset: &AssetPayload, dialect: SqlDialect, known_tables: &[DiscoveredTable], is_admin: bool) -> Result<(), BiError>` (`FR-10a.5`, `AC-13`)
    - `compile_chart_query(dialect: SqlDialect, dataset: &DatasetDef, metrics: &[(&str, &MetricDef)], chart: &ChartDef, dashboard_filters: &[DashboardFilterDef], runtime_filters: &[RuntimeFilterInput], known_tables: &[DiscoveredTable], max_rows_cap: u64, enforce_table_acl: bool, is_admin: bool) -> Result<CompiledChartQuery, BiError>`

- [ ] **Step 1: Write failing unit & DataFusion integration tests in `calma-connector` and `calma-bi/src/compiler.rs`**

Cover:
1. `LocalFileEngine::execute_parameterized` executes `$1`, `$2`, `$3` (`Text`, `Int64`, `Date`) against a real Parquet table via DataFusion `with_param_values` and returns exact filtered rows; ClickHouse request spec builder emits `param_calma_p0` query params for `{calma_p0:String}` / `{calma_p1:Int64}` without placing secrets in URLs.
2. `compile_chart_query` across `Postgres`, `ClickHouse`, and `LocalFile`:
   - Quotes identifiers per dialect (`"col"` vs `` `col` ``), wraps `FROM (<dataset.sql>) AS _calma_ds` (supporting `WITH ... SELECT` dataset SQL), compiles `TimeGrain` (`DATE_TRUNC('month', ...)` vs `toStartOfMonth(...)`), attaches Metric `filterSql` via AST `FILTER (WHERE <cond>)`, and applies `GROUP BY`, `ORDER BY`, and clamped `LIMIT`.
   - Compiles `eq`, `in`, `gte`, `lte`, and `between` dashboard filters into `$1..$N` (PG/DataFusion) or `{calma_p0:Type}` (ClickHouse) placeholders with typed `QueryParam`s — an injection attempt like `RuntimeFilterInput { filter_id: "region", value: json!("APAC' OR 1=1 --") }` stays a bound `QueryParam::Text` literal and returns 0 forged rows!
   - Coerces ISO date / RFC 3339 timestamp / UUID string filter values to `QueryParam::Date` / `Timestamptz` / `Timestamp` / `Uuid` when `known_tables` identifies the column as `date` / `timestamp*` / `uuid`, and rejects malformed dates (`"not-a-date"`) with `400 VALIDATION_ERROR` (Review Focus #3).
3. `validate_asset_sql_at_commit` & `compile_chart_query` reject `MetricDef { expression: "SUM(x)) ; DROP TABLE orders --", .. }`, `DatasetDef { sql: "SELECT pg_read_file('/etc/passwd')", .. }`, and `ClickHouse` `url(...)` with `BiError::NotReadOnly` → `400 QUERY_NOT_READ_ONLY` (`FR-10a.5`, `AC-13`).

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd calma && cargo test -p calma-connector -p calma-bi -j 1`
Expected: FAIL (missing `execute_parameterized` and `compiler` module)

- [ ] **Step 3: Implement `execute_parameterized` in `calma-connector` and `compiler.rs` in `calma-bi`**

Ensure `execute(&self, ctx, sql, caps)` delegates to `self.execute_parameterized(ctx, sql, &[], caps)` so there is zero duplicate execution logic across the three engines.

- [ ] **Step 4: Run tests & clippy to verify Task 3 passes**

Run: `cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-connector -p calma-bi -j 1`
Expected: PASS

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-connector calma/crates/calma-bi
git commit -m "feat(calma): M4 task 3 — parameterized engine queries and BI SQL compiler"
```

---

### Task 4: `calma-api` — Workspace, Dashboards Publish/Isolation, Chart/Dataset Data & VCS HTTP Routes

**Files:**
- Modify: `calma/crates/calma-api/Cargo.toml`
- Create: `calma/crates/calma-api/src/routes/workspace.rs`
- Create: `calma/crates/calma-api/src/routes/vcs.rs`
- Modify: `calma/crates/calma-api/src/routes/dashboards.rs`
- Modify: `calma/crates/calma-api/src/routes/connectors.rs`
- Modify: `calma/crates/calma-api/src/routes/mod.rs`
- Delete: `calma/crates/calma-api/src/routes/rbac_stubs.rs`
- Modify: `calma/crates/calma-api/tests/m1_api_tests.rs`
- Test: `calma/crates/calma-api/tests/m4_api_tests.rs`

**Interfaces:**
- Consumes: `WorkspaceRepo`, `ConnectorRepo`, `SyncRepo`, `AuditRepo`, `calma-bi` (`canonical`, `diff_blame`, `integrity`, `compiler`), `calma-connector` (`EngineRegistry`, `guard`, `SqlDialect`).
- Produces HTTP endpoints (all `camelCase` JSON matching Spec 01 API Contracts):
  - `GET /api/v1/workspace` (`viewer` → published dashboard snapshots + their pinned charts only; `?mode=head` → `403 FORBIDDEN` for `viewer`; `admin`/`editor` → `HEAD` datasets with `warnings`, metrics, charts, dashboards, `headCommitId`)
  - `GET /api/v1/dashboards` (`viewer` → only published dashboards with `name` & `definition` resolved from `published_commit_id` blobs; `admin`/`editor` → all `HEAD` dashboards)
  - `POST /api/v1/dashboards/{id}/publish` (`admin` | `editor` → pins `published_commit_id` to current `main` `head_commit_id`, emits `dashboard.publish` audit event)
  - `DELETE /api/v1/dashboards/{id}/publish` (`admin` | `editor` → sets `published_commit_id = NULL`, emits `dashboard.unpublish` audit event, returns `204 No Content`)
  - `POST /api/v1/datasets/{id}/preview` (`admin` | `editor` → executes guarded `HEAD` dataset SQL with default `maxRows = 500` clamped to `NFR-4`, returns `QueryExecuteResponse` + `warnings`)
  - `POST /api/v1/charts/{id}/data` (`admin` | `editor` → compiles & executes `HEAD` chart + metrics + dataset with `NFR-4` caps)
  - `POST /api/v1/dashboards/{id}/charts/{chart_id}/data` (`admin` | `editor` | `viewer` → requires non-null `published_commit_id` (`404` if unpublished), verifies `chart_id` is in pinned `dashboard.layout` (`404` if unattached — Review Focus #1), resolves chart + metrics + dataset strictly from `published_commit_id` blobs, enforces `is_queryable` table ACL (`is_admin = false` for non-admins), binds typed runtime filters)
  - `GET /api/v1/commits?limit=50&cursor=<id>` (`admin` | `editor`)
  - `POST /api/v1/commits` (`admin` | `editor` → `201 Created` `CommitDto`)
  - `GET /api/v1/commits/diff?from=<id>&to=<id>` (`admin` | `editor` → `StructuralDiffResponse`)
  - `GET /api/v1/blame?assetType=<type>&assetId=<id>` (`admin` | `editor` → `BlameResponse`)
  - `POST /api/v1/commits/{id}/rollback` (`admin` | `editor` → `201 Created` `CommitDto`)
  - `DELETE /api/v1/connectors/{id}` updated to check `list_datasets_referencing_connector` alongside `list_sync_pipelines_for_connector`, returning `409 Conflict` with `details: { "syncPipelineIds": [...], "datasetIds": [...] }` (`FR-6`, Review Focus #2).

- [ ] **Step 1: Write failing integration tests in `calma/crates/calma-api/tests/m4_api_tests.rs` and update `m1_api_tests.rs`**

Using real uploaded CSV/Parquet (`local_file` DataFusion) + real SQLite WAL in `m4_api_tests.rs`, cover:
1. **`AC-4` (full)**: `viewer` gets `200` on `GET /api/v1/dashboards`, `GET /api/v1/workspace` (published-only), and `POST /api/v1/dashboards/{id}/charts/{chart_id}/data`; gets `403` on `GET /api/v1/workspace?mode=head`, `POST /api/v1/datasets/{id}/preview`, `POST /api/v1/charts/{id}/data`, `POST /api/v1/dashboards/{id}/publish`, `DELETE /api/v1/dashboards/{id}/publish`, `GET /api/v1/commits`, `POST /api/v1/commits`, `GET /api/v1/commits/diff`, `GET /api/v1/blame`, and `POST /api/v1/commits/{id}/rollback`.
2. **`AC-10` & Review Focus #1**: `editor` uploads `sales.csv`, commits `C1` (Dataset + Metric `SUM(amount)` + Bar Chart + Dashboard `"Sales"` + unattached Chart `secret_chart`), publishes `"Sales"` → `viewer` queries `Sales` chart data (`200` with exact aggregated sums + runtime `eq`/`in`/`between` filters, while `APAC' OR 1=1 --` filter returns 0 rows and requesting `secret_chart` under `Sales` returns `404`); `editor` commits `C2` renaming `"Sales"` to `"Sales WIP"` without publishing → `viewer` still sees `"Sales"` from `C1`, `editor` sees `"Sales WIP"` from `C2`.
3. **`AC-12`**: Alice commits `C1` (`Sales v1` with 2-chart layout + `GMV = SUM(price)`), Bob commits `C2` (`Sales v2`, resizes chart width, `GMV = SUM(net_price)`) → `GET /api/v1/commits/diff?from=C1&to=C2` emits `/title`, `/layout/<chartId>/w`, and `/expression`; `GET /api/v1/blame` attributes `/expression` to Bob (`C2`) and untouched fields to Alice (`C1`); `POST /api/v1/commits/{c1}/rollback` with `assetTargets: [{ assetType: "metric", assetId: gmv }]` creates `C3` restoring `SUM(price)` while keeping `"Sales v2"` and leaving `C1`/`C2` immutable.
4. **`AC-13` (`FR-10a.5`)**: `POST /api/v1/commits` with `MetricDef { expression: "SUM(x)) ; DROP TABLE orders --" }` returns `400 QUERY_NOT_READ_ONLY` and creates no commit.
5. **`AC-15` & `EC-3`**: Dashboards `Sales` and `Ops` share Metric `GMV`, both published at `C1`; `C2` updates `GMV` to `SUM(net_price)` and only `Sales` is republished → `Sales` serves `SUM(net_price)` while `Ops` still serves `SUM(price)`! Concurrent disjoint edits from stale `parentCommitId: C2` fast-forward as `C4` (parent `C3`), while overlapping edit on the same chart returns `409 HEAD_MOVED` listing the chart ID.
6. **`EC-7`, `FR-6` & `FR-11` (Review Focus #2)**: Deleting a referenced Dataset/Metric/Chart, partial rollback breaking a reference, deleting a published Dashboard before unpublishing, and `DELETE /api/v1/connectors/{id}` when referenced by a Dataset (even only via a pinned published commit!) all return `409 Conflict` with blocking IDs; Dataset targeting a ClickHouse `sync_pipeline` table without `FINAL` surfaces the `FR-11` warning in `GET /api/v1/workspace`.
7. In `m1_api_tests.rs`: remove `not_implemented_stub_answers_501_with_not_implemented_code` (0 `501` stubs remain in Spec 01) and assert `AC-4` viewer `403` across `/api/v1/commits`, `/api/v1/commits/diff`, and `/api/v1/blame`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cd calma && cargo test -p calma-api --test m4_api_tests -j 1`
Expected: FAIL (`404` / `501` / missing modules)

- [ ] **Step 3: Implement `workspace.rs`, `vcs.rs`, `dashboards.rs`, `connectors.rs`, and `mod.rs` (removing `rbac_stubs.rs`)**

Ensure every mutating endpoint runs behind CSRF + `guard_writer` middleware and writes an `audit_events` entry (`workspace.commit`, `workspace.rollback`, `dashboard.publish`, `dashboard.unpublish`).

- [ ] **Step 4: Run all `calma-api` tests & clippy to verify Task 4 passes**

Run: `cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-api -j 1`
Expected: PASS (`m1_api_tests`, `m2_api_tests`, `m3_api_tests`, `m4_api_tests` all green)

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-api
git commit -m "feat(calma): M4 task 4 — BI authoring, publish isolation, and VCS API routes"
```

---

### Task 5: `calma bench` Subcommand & `NFR-2` (500 Assets / 2,000 Commits `< 200 ms` p95) Verification

**Files:**
- Modify: `calma/crates/calma-cli/Cargo.toml`
- Modify: `calma/crates/calma-cli/src/cli.rs`
- Modify: `calma/crates/calma-cli/src/main.rs`
- Create: `calma/crates/calma-cli/src/bench.rs`
- Test: `calma/crates/calma-cli/tests/m4_bench_tests.rs`

**Interfaces:**
- Consumes: `SqliteStore`, `WorkspaceRepo`, `UserRepo`, `ConnectorRepo`, `calma-bi` (`canonicalize_asset`, `AssetPayload`), `calma-api` (`build_api_router`, `AppState`).
- Produces CLI subcommands (`NFR-2`, `NFR-10`):
  - `calma bench seed --assets <usize> --commits <usize>` (defaults: `--assets 500 --commits 2000`): initializes SQLite WAL in `CALMA_DATA_DIR`, creates benchmark admin + connector if absent, seeds `assets` interconnected BI assets (`100` datasets, `150` metrics, `150` charts, `100` dashboards scaled proportionally to `--assets`) in commit `1`, and appends `commits - 1` realistic incremental commits (updating rotating dashboards/charts/metrics through `WorkspaceRepo::append_workspace_commit`) plus publishes half the dashboards.
  - `calma bench run [--iterations <usize>] [--max-p95-ms <f64>]` (defaults: `--iterations 40 --max-p95-ms 200.0`): drives the real `build_api_router` in-process against `CALMA_DATA_DIR/calma.db`, measuring `p50`, `p95`, `p99`, and `max` latency (ms) for `GET /api/v1/workspace`, `GET /api/v1/dashboards`, `GET /api/v1/commits?limit=50`, `GET /api/v1/commits/diff?from=<c_early>&to=<c_head>`, and `GET /api/v1/blame?assetType=dashboard&assetId=<hot_dashboard>`, printing JSON results to stdout and returning non-zero exit code if any endpoint's `p95 >= max_p95_ms`.

- [ ] **Step 1: Write failing CLI integration test in `calma/crates/calma-cli/tests/m4_bench_tests.rs`**

Invoke the compiled `calma` binary in a temp `CALMA_DATA_DIR` with `calma bench seed --assets 50 --commits 100` followed by `calma bench run --iterations 15 --max-p95-ms 200`, asserting exit code `0` and valid JSON output reporting `p95Ms < 200.0` for all 5 endpoints.

- [ ] **Step 2: Run test to verify it fails**

Run: `cd calma && cargo test -p calma-cli --test m4_bench_tests -j 1`
Expected: FAIL (`unrecognized subcommand 'bench'`)

- [ ] **Step 3: Implement `bench.rs` and wire `Command::Bench` in `cli.rs` & `main.rs`**

- [ ] **Step 4: Run `m4_bench_tests` AND execute the full Spec `500 assets / 2,000 commits` `NFR-2` benchmark**

Run:
```bash
cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-cli -j 1
```
Then run the full `NFR-2` benchmark against a fresh temp directory:
```bash
cd calma && BENCH_DIR=$(mktemp -d) && CALMA_DATA_DIR="$BENCH_DIR" cargo run --release -p calma-cli -j 1 -- bench seed --assets 500 --commits 2000 && CALMA_DATA_DIR="$BENCH_DIR" ./target/release/calma bench run --iterations 50 --max-p95-ms 200 && rm -rf "$BENCH_DIR"
```
Expected: PASS with every endpoint's measured `p95Ms < 200.0` (if any endpoint exceeds `200 ms`, add/tune the SQLite index or query in this task and re-measure before committing — Review Focus #5).

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-cli
git commit -m "feat(calma): M4 task 5 — calma bench seed/run for NFR-2 p95 verification"
```

---

### Task 6: Real-Container End-to-End Vertical Slice AC Tests (`Postgres 16` + `ClickHouse 24.8`) & CI Wiring

**Files:**
- Create: `calma/crates/calma-api/tests/m4_container_tests.rs`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: `build_api_router`, `SyncExecutor` (`calma-sync`), `testcontainers` (`postgres:16-alpine` & `clickhouse/clickhouse-server:24.8` verified against `calma/ci/versions.toml`).
- Produces: Real-container vertical-slice test suite (`#[ignore]` locally so `cargo test --workspace` stays Docker-free, executed live in GitHub Actions `container-tests`).

- [ ] **Step 1: Write `calma/crates/calma-api/tests/m4_container_tests.rs` (`#[ignore]`)**

Cover the complete Spec 01 vertical slice against real PostgreSQL 16 and ClickHouse 24.8 containers:
1. Seed PostgreSQL `public.orders` (with `DATE`, `TIMESTAMPTZ`, `NUMERIC(12,2)`, and `TEXT` columns), test both PG & CH connectors via `POST /api/v1/connectors/{id}/test`, and run an incremental `PostgreSQL → ClickHouse` sync pipeline creating `analytics.raw_orders` (`ReplacingMergeTree`).
2. Author a ClickHouse Dataset without `FINAL` → verify `FR-11` warning appears; update Dataset to `SELECT ... FROM analytics.raw_orders FINAL` → warning clears; author a second PostgreSQL Dataset directly on `public.orders` to verify typed `DATE` / `TIMESTAMPTZ` / `TEXT` parameterized filters against live PostgreSQL 16 (Review Focus #3).
3. Author Metric `GMV` (`SUM(amount)`), ECharts `bar` Chart (`timeGrain: "day"`, `dimensionColumns: ["region"]`), and Dashboards `Sales` and `Ops` sharing `GMV`; commit `C1` and publish both (`AC-10`, `AC-15`).
4. Verify `viewer` executes `POST /api/v1/dashboards/{sales}/charts/{chart}/data` with `eq`, `in`, and `between` filters against live ClickHouse 24.8 and PostgreSQL 16 (`200 OK`, exact numbers), while `editor` commits `C2` (`Sales WIP` + `GMV = SUM(net_amount)`) and publishes **only** `Sales` → `viewer` sees `Sales` serving `SUM(net_amount)` and `Ops` still serving `SUM(amount)` from `C1` (`AC-10`, `AC-15`).
5. Verify `GET /api/v1/commits/diff`, `GET /api/v1/blame`, partial `POST /api/v1/commits/{c1}/rollback` (`AC-12`), and commit-time rejection (`400 QUERY_NOT_READ_ONLY`) of malicious PG/CH expressions (`AC-13`).

- [ ] **Step 2: Wire `m4_container_tests` into `.github/workflows/ci.yml` `container-tests`**

Add step:
```yaml
      - name: Run real-container M4 AC-4/AC-10/AC-12/AC-13/AC-15 vertical-slice tests
        run: cargo test -p calma-api --test m4_container_tests -- --ignored --nocapture --test-threads=1
```

- [ ] **Step 3: Verify compilation & clippy of `m4_container_tests`**

Run: `cd calma && cargo fmt --all --check && cargo clippy --workspace --all-targets -j 1 -- -D warnings && cargo test -p calma-api --test m4_container_tests --no-run -j 1`
Expected: PASS (compiles cleanly with zero warnings)

- [ ] **Step 4: Commit**

```bash
git add calma/crates/calma-api/tests/m4_container_tests.rs .github/workflows/ci.yml
git commit -m "test(calma): M4 task 6 — real-container BI/VCS vertical-slice tests and CI"
```

---

### Task 7: SPA BI Studio, Apache ECharts, `>= 50`-Step Undo/Redo, VCS Drawer, Published Viewer & Playwright E2E

**Files:**
- Modify: `calma/web/package.json`
- Modify: `calma/web/package-lock.json`
- Modify: `calma/web/src/api.ts`
- Create: `calma/web/src/undoRedo.ts`
- Create: `calma/web/src/EChartCard.tsx`
- Create: `calma/web/src/BiStudioPanel.tsx`
- Create: `calma/web/src/VcsDrawer.tsx`
- Create: `calma/web/src/PublishedDashboardsView.tsx`
- Modify: `calma/web/src/App.tsx`
- Create: `calma/web/e2e/calma-m4-bi-vcs.spec.ts`
- Modify: `calma/web/e2e/calma-m1-m2.spec.ts`
- Modify: `calma/README.md`

**Interfaces:**
- Consumes: All Task 4 `/api/v1/workspace`, `/api/v1/dashboards*`, `/api/v1/datasets/:id/preview`, `/api/v1/charts/:id/data`, `/api/v1/commits*`, and `/api/v1/blame` HTTP contracts.
- Produces:
  - `undoRedo.ts`: immutable `UndoRedoState<T>` (`capacity >= 100`, exceeding `FR-16`'s `50`-step floor) with `applyDraftMutation(state, next, coalesceKey?, nowMs?)` (coalescing rapid move/resize/typing bursts within `400 ms`), `undoDraft(state)`, `redoDraft(state)`, `markCommitted(state, headSnapshot)`.
  - `EChartCard.tsx`: tree-shaken `echarts/core` renderer (`BarChart`, `LineChart`, `PieChart`, `ScatterChart` — `area` via `LineChart` `areaStyle`) plus responsive `table` and `kpi` renderers.
  - `BiStudioPanel.tsx` (`admin` / `editor`):
    - Sub-tabs: **Dashboards**, **Charts**, **Metrics**, **Datasets**, and **History & VCS** (`VcsDrawer.tsx`).
    - Dataset editor with live SQL preview + `FR-11` `ReplacingMergeTree` missing-`FINAL`/`argMax` warning banner.
    - Metric & Chart builders with live `POST /api/v1/charts/:id/data` ECharts preview.
    - Dashboard grid editor: add/remove charts, move (`x`, `y`) & resize (`w`, `h`) controls/drag with coalesced Undo/Redo, dashboard filter definitions, **Undo** (`Ctrl+Z`), **Redo** (`Ctrl+Y` / `Ctrl+Shift+Z`), **Commit changes…** (`Ctrl+S`), **Publish** / **Unpublish** actions, and `window` `beforeunload` dirty guard (`OS-13`, `NFR-8`, `AC-11`).
  - `VcsDrawer.tsx`: Commit message modal, Commit History timeline, two-commit Structural Diff table (`/layout/<chartId>/w`), per-asset Field Blame table, and Full / Selected-Asset Partial Rollback button.
  - `PublishedDashboardsView.tsx` (`viewer`, `editor`, `admin`): lists published dashboards, renders typed runtime filter controls, and loads each attached chart via `POST /api/v1/dashboards/:id/charts/:chartId/data` (`AC-4`, `AC-10`, `AC-15`).
  - `App.tsx`: `viewer` sees **Dashboards** (`PublishedDashboardsView`) and zero writer/admin tabs (update `calma-m1-m2.spec.ts` viewer tab assertion accordingly while keeping `Sync Pipelines`/`Connectors`/`Query Console`/`BI Studio`/`Users` absent for `viewer`); `editor`/`admin` gain **Dashboards** and **BI Studio** with zero horizontal overflow at `1280×720`.

- [ ] **Step 1: Install `echarts@^6.1.0` (`Apache-2.0`) and write `calma/web/e2e/calma-m4-bi-vcs.spec.ts` failing E2E tests**

In `calma-m4-bi-vcs.spec.ts` (`1280×720`, zero `pageerror`, zero unexpected console errors, zero horizontal overflow), test against the real `calma` binary:
1. **`AC-10` & `AC-11`**: `editor` uploads a CSV table, opens **BI Studio**, creates a Dataset, Metric `GMV` (`SUM(amount)`), two ECharts charts (`Chart A` bar, `Chart B` KPI), and Dashboard `Sales` attaching both charts; commits `C1`; then performs 3 draft edits on `Sales` (moves `Chart A`, resizes `Chart B` width `6 → 12`, deletes `Chart B`), presses `Ctrl+Z` twice → `Chart B` reappears at pre-resize width `6`; presses `Ctrl+Y` once → `Chart B` width becomes `12` with commit count still `1` (`AC-11`); discards/resets or commits & publishes `Sales` at `C1`.
2. **`AC-4` & `AC-10` isolation**: `viewer` signs in, sees **Dashboards** (and zero writer tabs), views `Sales` with rendered ECharts canvas + KPI value; `editor` renames `Sales` to `Sales WIP` and commits `C2` without publishing → `viewer` refreshes and still sees `Sales` while `editor` sees `Sales WIP`.
3. **`AC-12` VCS UI**: `editor` opens **History & VCS**, compares `C1` → `C2` structural diff, inspects Blame on `Sales` / `GMV`, triggers a Partial Rollback restoring the selected asset into new commit `C3`, and verifies `C1` and `C2` remain in history.

- [ ] **Step 2: Implement `api.ts`, `undoRedo.ts`, `EChartCard.tsx`, `BiStudioPanel.tsx`, `VcsDrawer.tsx`, `PublishedDashboardsView.tsx`, `App.tsx`, and update `calma/README.md`**

- [ ] **Step 3: Build web assets, rebuild `calma-cli` single binary, and run full local verification**

Run sequentially:
1. `python3 scripts/spec_validator.py --file docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md --strict` → score `>= 80`
2. `cd calma/web && npx tsc --noEmit && npm run build` → PASS
3. `cd calma && cargo fmt --all --check` → PASS
4. `cd calma && cargo clippy --workspace --all-targets -j 1 -- -D warnings` → PASS
5. `cd calma && cargo test --workspace -j 1` → PASS (0 failed)
6. `cd calma && cargo audit` → PASS (0 Critical/High advisories)
7. `cd calma && cargo build -p calma-cli -j 1 && cd web && npm run test:e2e` → PASS (all M1–M4 E2E specs green at `1280×720`)

- [ ] **Step 4: Commit**

```bash
git add calma/web calma/README.md
git commit -m "feat(calma): M4 task 7 — BI Studio SPA, ECharts, Undo/Redo, VCS UI, and E2E"
```
