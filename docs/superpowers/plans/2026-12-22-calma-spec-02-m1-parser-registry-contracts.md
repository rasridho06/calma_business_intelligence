# Calma Spec 02 — Milestone M1 (Artifact Parser, Project Registry & Contracts) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship Milestone M1 of Calma Spec 02 — delivering the SQLite `dbt` & contracts metadata store, safe `dbt` project registration (`managed_bundle` archive extraction + `admin`-only `local_path` sandbox), native Rust `manifest.json` (v10–v12) and `run_results.json` (v4–v6) parsing with Python-free artifact import, VCS-tracked `DatasetDef.contract` with stable-ID diff/blame, and warehouse-executed SQL Data Contract verification across PostgreSQL 16, ClickHouse 24.8 LTS, and Apache DataFusion.

**Architecture:** `calma-core` adds the four Spec 02 `ErrorCode` variants and `CALMA_DBT_*` / `CALMA_PYTHON` / `CALMA_UV_*` configuration fields. `calma-store` adds migration `0004_spec02_dbt_lineage.sql` and repository traits `DbtRepo` + `ContractRepo` without altering Spec 01 VCS tables. `calma-bi` extends `DatasetDef` with optional `contract: Option<DatasetContractDef>` (preserving byte-for-byte JCS canonical JSON and SHA-256 blob hashes when omitted, and projecting `/contract/columns/<name>/...` in diff/blame). A new pure-Rust crate `calma-dbt` implements streaming `.tar.gz`/`.zip` bundle validation & extraction, `local_path` symlink-safe containment under `CALMA_DBT_PROJECTS_ROOT`, native `manifest.json`/`run_results.json` parsing, and guarded read-only aggregate SQL contract evaluation via `ConnectorEngine`. `calma-api` wires `/api/v1/dbt-projects*` (registry, bundle, artifacts, nodes) and `/api/v1/contracts/*` behind `guard_writer` plus the `409 Conflict` connector-deletion guard.

**Tech Stack:** Rust stable (2021 edition), `axum 0.8`, `tokio 1`, `sqlx 0.9` (`sqlite` + `postgres`), `datafusion 56`, `sqlparser 0.63`, `flate2 1.1`, `tar 0.4`, `zip 9` (`default-features = false, features = ["deflate"]`, MIT), `serde_norway 0.9` (MIT OR Apache-2.0), `testcontainers 0.29` (`postgres:16-alpine` & `clickhouse/clickhouse-server:24.8`).

**Spec:**
- Approved Spec: `docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md`
- Extracted TDD Stubs: `docs/superpowers/plans/2026-12-22-calma-spec-02-test-stubs.rs`
- M1 Scope: **FR-1, FR-2, FR-7, FR-8, FR-12, FR-13, FR-16 (M1 routes)**, **EC-3, EC-9, EC-11**, **NFR-1, NFR-2, NFR-3, NFR-4, NFR-5, NFR-7, NFR-8**
- M1 Exit Gate: **AC-2, AC-6, AC-10, AC-11, AC-13 (M1 routes)**

## Global Constraints

- **Core operates without Python (`FR-3`, `FR-8`, `NFR-5`)**: All M1 features (project registration, bundle upload, `manifest.json`/`run_results.json` import, node catalog listing, VCS dataset contracts, and warehouse SQL contract checks) MUST run in 100% pure Rust with zero Python or `uv` invocation.
- **Strict connector & archive boundaries (`FR-1`, `FR-2`, `EC-3`, `OS-2`)**: `dbt` projects only bind to `postgres` or `clickhouse` connectors (`local_file` → `400 VALIDATION_ERROR`). Uploaded `.tar.gz`/`.zip` bundles MUST enforce compressed `<= CALMA_MAX_UPLOAD_BYTES`, actual uncompressed bytes `<= 262_144_000` (250 MiB), entry count `<= 5,000` (`413 BYTE_LIMIT_EXCEEDED`), require root `dbt_project.yml`, strip any `profiles.yml`, and reject `..`, absolute paths, symlinks, hardlinks, device nodes, and `models/**/*.py` (`400 VALIDATION_ERROR`). `local_path` requires `UserRole::Admin` (`403 FORBIDDEN` for `Editor`) and `CALMA_DBT_PROJECTS_ROOT` set with canonical containment (`400 VALIDATION_ERROR` otherwise).
- **Backward-compatible VCS `DatasetDef` blobs (`FR-12`, `AC-10`)**: `DatasetDef` without `contract` MUST serialize to the exact same RFC 8785 JCS bytes and SHA-256 `blob_hash` as Spec 01. When `contract` is present, `contract.columns` MUST be sorted canonically by UTF-16 code units of `name` and projected by `name` in diff/blame (`/contract/columns/<name>/...`).
- **Guarded warehouse-executed contract SQL (`FR-13`, `NFR-4`, `EC-9`, `EC-11`)**: Every SQL statement executed by `POST /api/v1/contracts/check` MUST pass `calma_connector::sqlguard`, re-verify `CALMA_CONNECTOR_HOST_ALLOWLIST` (`EC-9`), execute through `ConnectorEngine` within `QueryCaps` (`timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520`), and check the entire relation (never a 50-row preview slice).
- **Low-memory local Rust builds (`NFR-8`)**: Use only pure-Rust permissive crates (`Apache-2.0` / `MIT`; avoid `serde_yaml` `RUSTSEC-2024-0320` and C compression `*-sys` crates). Keep all Spec 02 non-container API tests in one binary (`spec02_api_tests.rs`) and container API tests in one binary (`spec02_container_tests.rs`) to minimize linker RAM and `target/` size; run local cargo commands serially (`jobs = 2`, `debug = 0`).

## Review Focus

1. **Zip-bomb lying in ZIP central-directory headers (`EC-3`, `FR-2`)**: A crafted `.zip` entry can declare `size() == 64` in its header while inflating to `1 GiB`. Checking `ZipFile::size()` alone does not stop memory/disk exhaustion; `calma-dbt::bundle` MUST wrap each entry reader in `io::Read::take(remaining_budget + 1)` and abort with `413 BYTE_LIMIT_EXCEEDED` + temp dir cleanup the moment actual decompressed bytes exceed `262_144_000` (tested in Task 3).
2. **Symlink escape inside a valid `local_path` project root (`FR-2`, `AC-2`)**: `canonicalize("/srv/dbt/proj")` passes `starts_with("/srv/dbt")` even when `/srv/dbt/proj/models/leak.sql` is a symlink to `/etc/hostname`. `calma-dbt::local_path` MUST walk all directory entries with `fs::symlink_metadata` and reject any symlink whose canonical target escapes `canonical_root` (tested in Task 3).
3. **`dbt-core` generic schema tests stored as separate `test.*` nodes (`FR-7`, `AC-6`)**: In real `dbt-core` v10–v12 `manifest.json`, `not_null`, `unique`, and `accepted_values` tests defined in `schema.yml` appear as `nodes["test.<pkg>...."]` with `attached_node` (or single `depends_on.nodes` entry), `column_name`, and `test_metadata` (`name`, `kwargs.values`), whereas `model.columns[col].constraints` is populated only when `contract.enforced: true`. `calma-dbt::artifacts` MUST synthesize `dbt_node_columns` constraints from **both** `columns[].constraints` and attached `test.*` nodes (tested in Task 3).
4. **Arrow wrapper types in ClickHouse & PostgreSQL contract checks (`FR-13`, `AC-11`)**: ClickHouse `ArrowStream` reports `Dictionary(_, Utf8)` for `LowCardinality(String)` and `Decimal128(p, s)` for `Decimal(p, s)`, while PostgreSQL reports `Timestamp(Microsecond, Some("UTC"))` for `TIMESTAMPTZ` and fixed/string UUID representations. Exact type-name equality falsely fails valid columns; `calma-dbt::contracts` MUST normalize Arrow `DataType` strings into the 9 canonical `ContractColumnType` families (tested in Tasks 4 & 5).
5. **`NULL` inflation in SQL `uniqueness` contract checks (`FR-13`, `EC-11`, `AC-11`)**: Computing `COUNT(*) - COUNT(DISTINCT col)` counts `NULL` rows as duplicates because `COUNT(*)` counts `NULL` while `COUNT(DISTINCT col)` ignores `NULL`. A column with `nullable: true, unique: true` and two `NULL` rows MUST pass uniqueness; the uniqueness SQL expression MUST be `COUNT(<quoted_col>) - COUNT(DISTINCT <quoted_col>)` (tested in Task 4).

## File Map

```text
calma/Cargo.toml                                                     # Task 3: add crates/calma-dbt, flate2, tar, zip, serde_norway
calma/crates/calma-core/src/{error.rs,config.rs}                     # Task 1: Spec 02 ErrorCode variants & CALMA_DBT_* / CALMA_PYTHON / CALMA_UV_* config
calma/crates/calma-store/migrations/0004_spec02_dbt_lineage.sql      # Task 1: dbt_projects, dbt_runs, dbt_nodes, dbt_node_columns, dbt_run_node_results, contract_check_runs
calma/crates/calma-store/src/{models.rs,traits.rs,sqlite.rs,lib.rs}  # Task 1: DbtRepo & ContractRepo traits + SqliteStore implementation
calma/crates/calma-store/tests/spec02_store_tests.rs                 # Task 1: schema constraints, active-run partial index, atomic manifest snapshot replace
calma/crates/calma-bi/src/{models.rs,diff_blame.rs,lib.rs}           # Task 2: DatasetContractDef, JCS canonicalization, /contract/columns/<name> projection
calma/crates/calma-dbt/                                              # Task 3 & 4: new crate — dbt bundle/artifact parser & warehouse contract engine
  Cargo.toml
  src/lib.rs
  src/error.rs                                                       # DbtError -> ApiError mapping
  src/bundle.rs                                                      # Streaming .tar.gz / .zip extraction, zip-bomb & traversal guard, profiles.yml strip
  src/local_path.rs                                                  # CALMA_DBT_PROJECTS_ROOT realpath + recursive symlink containment validator
  src/artifacts.rs                                                   # Native Rust manifest.json (v10–v12) & run_results.json (v4–v6) parser
  src/contracts.rs                                                   # Task 4: guarded read-only SQL contract check engine (Dataset & dbt_model)
  tests/m1_dbt_unit_tests.rs                                         # Task 3 & 4: bundle guards, manifest v12/v99 parser, DataFusion 15k-row contract checks
calma/crates/calma-api/Cargo.toml                                    # Task 5: depend on calma-dbt
calma/crates/calma-api/src/routes/{dbt.rs,contracts.rs,connectors.rs,mod.rs} # Task 5: M1 /dbt-projects*, /contracts/* routes & connector 409 guard
calma/crates/calma-api/tests/spec02_api_tests.rs                     # Task 5: non-Docker AC-2, AC-6, AC-10, AC-11, AC-13, EC-3, EC-9, EC-11
calma/crates/calma-api/tests/spec02_container_tests.rs               # Task 5: real PG 16 & ClickHouse 24.8 15,000-row contract check AC-11
.github/workflows/ci.yml                                             # Task 5: run spec02_container_tests in container-tests job
```

---

### Task 1: Spec 02 Core Error/Config & SQLite Store (`0004_spec02_dbt_lineage.sql`, `DbtRepo`, `ContractRepo`)

**Files:**
- Modify: `calma/crates/calma-core/src/error.rs`
- Modify: `calma/crates/calma-core/src/config.rs`
- Create: `calma/crates/calma-store/migrations/0004_spec02_dbt_lineage.sql`
- Modify: `calma/crates/calma-store/src/models.rs`
- Modify: `calma/crates/calma-store/src/traits.rs`
- Modify: `calma/crates/calma-store/src/sqlite.rs`
- Modify: `calma/crates/calma-store/src/lib.rs`
- Test: `calma/crates/calma-store/tests/spec02_store_tests.rs`

**Interfaces:**
- Consumes: `SqliteStore`, `ConnectorRepo`, `UserRepo`, `ApiError`.
- Produces:
  - In `calma_core::ErrorCode`: add `DbtRuntimeUnavailable`, `DbtAlreadyRunning`, `DbtRunTimeout`, `UnsupportedDbtArtifactVersion` (serializing to `SCREAMING_SNAKE_CASE`).
  - In `calma_core::AppConfig`:
    - `pub dbt_projects_root: Option<PathBuf>` (`CALMA_DBT_PROJECTS_ROOT`, trimmed non-empty)
    - `pub python_bin: Option<PathBuf>` (`CALMA_PYTHON`, trimmed non-empty)
    - `pub uv_bin: Option<PathBuf>` (`CALMA_UV_BIN`, trimmed non-empty)
    - `pub uv_find_links: Option<PathBuf>` (`CALMA_UV_FIND_LINKS`, trimmed non-empty)
    - `pub dbt_offline: bool` (`CALMA_DBT_OFFLINE`, accepts `"1" | "true"` vs `"0" | "false"`, invalid value returns startup config `Err`)
  - In `calma_store::models`:
    - `DbtSourceMode` (`ManagedBundle`, `LocalPath` — `"managed_bundle" | "local_path"`)
    - `DbtCommand` (`Parse`, `Compile`, `Run`, `Test`, `Build`, `Seed`, `ArtifactImport` — `"parse" | "compile" | "run" | "test" | "build" | "seed" | "artifact_import"`)
    - `DbtRunStatus` (`Queued`, `Running`, `Success`, `Failed`, `Cancelled` — `"queued" | "running" | "success" | "failed" | "cancelled"`)
    - `DbtResourceType` (`Model`, `Source`, `Seed`, `Snapshot`, `Test` — `"model" | "source" | "seed" | "snapshot" | "test"`)
    - `DbtProjectRecord`, `DbtRunRecord`, `DbtNodeRecord`, `DbtNodeColumnRecord`, `DbtRunNodeResultRecord`, `ContractTargetType` (`Dataset`, `DbtModel` — `"dataset" | "dbt_model"`), `ContractViolationRecord`, `ContractCheckRunRecord` (fields matching Spec 02 "Data Models").
  - In `calma_store::traits`:
    - `DbtRepo`:
      - `create_dbt_project(&self, project: &DbtProjectRecord) -> Result<(), ApiError>`
      - `get_dbt_project(&self, id: &str) -> Result<Option<DbtProjectRecord>, ApiError>`
      - `list_dbt_projects(&self) -> Result<Vec<DbtProjectRecord>, ApiError>`
      - `update_dbt_project(&self, project: &DbtProjectRecord) -> Result<bool, ApiError>` (returns `409 DBT_ALREADY_RUNNING` if an active `queued`/`running` run exists)
      - `delete_dbt_project(&self, id: &str) -> Result<bool, ApiError>` (returns `409 DBT_ALREADY_RUNNING` if an active run exists)
      - `list_dbt_projects_for_connector(&self, connector_id: &str) -> Result<Vec<String>, ApiError>`
      - `record_artifact_import_snapshot(&self, project_id: &str, manifest_hash: &str, imported_at: &str, triggered_by: &str, nodes: &[DbtNodeRecord], columns: &[DbtNodeColumnRecord], run_results: &[DbtRunNodeResultRecord]) -> Result<DbtRunRecord, ApiError>` (single `BEGIN IMMEDIATE` transaction: allocates next `run_seq`, inserts completed `dbt_runs` row with `command = 'artifact_import'`, replaces `dbt_nodes` + `dbt_node_columns` for `project_id`, inserts `dbt_run_node_results`, updates `dbt_projects.last_manifest_hash` & `last_manifest_at`; rejects with `409 DBT_ALREADY_RUNNING` if a run is currently `queued`/`running`)
      - `list_dbt_nodes(&self, project_id: &str) -> Result<Vec<(DbtNodeRecord, Vec<DbtNodeColumnRecord>, Option<DbtRunNodeResultRecord>)>, ApiError>` (attaches each node's latest `dbt_run_node_results` row from the most recent run of `project_id` that produced node results)
      - `get_dbt_node(&self, project_id: &str, unique_id: &str) -> Result<Option<(DbtNodeRecord, Vec<DbtNodeColumnRecord>)>, ApiError>`
      - `list_dbt_runs(&self, project_id: &str, limit: i64) -> Result<Vec<DbtRunRecord>, ApiError>`
      - `get_dbt_run(&self, run_id: &str) -> Result<Option<(DbtRunRecord, Vec<DbtRunNodeResultRecord>)>, ApiError>`
    - `ContractRepo`:
      - `insert_contract_check_run(&self, run: &ContractCheckRunRecord) -> Result<(), ApiError>`
      - `list_contract_check_runs(&self, target_type: ContractTargetType, target_id: &str, limit: i64) -> Result<Vec<ContractCheckRunRecord>, ApiError>`

- [ ] **Step 1: Write failing tests in `calma-core` and `calma/crates/calma-store/tests/spec02_store_tests.rs`**

Cover:
1. `AppConfig::from_env_map` parses `CALMA_DBT_PROJECTS_ROOT`, `CALMA_PYTHON`, `CALMA_UV_BIN`, `CALMA_UV_FIND_LINKS`, `CALMA_DBT_OFFLINE=true`, and rejects `CALMA_DBT_OFFLINE=maybe`.
2. `ErrorCode` serializes the 4 new variants (`"DBT_RUNTIME_UNAVAILABLE"`, `"DBT_ALREADY_RUNNING"`, `"DBT_RUN_TIMEOUT"`, `"UNSUPPORTED_DBT_ARTIFACT_VERSION"`).
3. `DbtRepo` creates/lists/updates/deletes `dbt_projects`, rejects duplicate `name` with `409 Conflict`, returns `list_dbt_projects_for_connector`, atomically replaces nodes/columns + records `run_seq` & summary counts in `record_artifact_import_snapshot`, returns latest `lastResult` in `list_dbt_nodes`, and enforces `idx_dbt_runs_one_active` (`409 DBT_ALREADY_RUNNING`).
4. `ContractRepo` persists and lists `contract_check_runs` newest-first, and `SqliteStore::backup_to` passes `PRAGMA integrity_check = "ok"` with Spec 02 rows populated (`NFR-6`).

- [ ] **Step 2: Run tests to verify failure**

Run: `cd calma && cargo test -p calma-core && cargo test -p calma-store --test spec02_store_tests`
Expected: FAIL (missing `ErrorCode` variants, config fields, `DbtRepo`, `ContractRepo`).

- [ ] **Step 3: Implement `calma-core` updates, `0004_spec02_dbt_lineage.sql`, and `DbtRepo` + `ContractRepo` in `calma-store`**

Ensure `0004_spec02_dbt_lineage.sql` matches Spec 02 "Data Models" verbatim (including `CHECK` constraints, `FOREIGN KEY` cascades, `idx_dbt_projects_connector`, `idx_dbt_runs_one_active`, `idx_dbt_nodes_relation`, and `idx_contract_check_runs_target`).

- [ ] **Step 4: Run tests to verify pass**

Run: `cd calma && cargo test -p calma-core && cargo test -p calma-store --test spec02_store_tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-core calma/crates/calma-store
git commit -m "feat(calma-store): Spec 02 M1 — dbt & contract SQLite schema and repositories"
```

---

### Task 2: VCS-Tracked `DatasetDef.contract` & Stable-ID Diff/Blame in `calma-bi`

**Files:**
- Modify: `calma/crates/calma-bi/src/models.rs`
- Modify: `calma/crates/calma-bi/src/diff_blame.rs`
- Modify: `calma/crates/calma-bi/src/lib.rs`

**Interfaces:**
- Consumes: `cmp_utf16`, `to_jcs_string`, `project_keyed_array`, `BiError`.
- Produces:
  - `ContractColumnType` (`Boolean`, `Int64`, `Float64`, `Decimal`, `String`, `Date`, `Timestamp`, `Uuid`, `Json` — `#[serde(rename_all = "lowercase")]`, `as_str()`)
  - `ColumnContractDef { pub name: String, pub expected_type: ContractColumnType, pub nullable: bool, pub unique: Option<bool>, pub accepted_values: Option<Vec<String>>, pub description: Option<String> }` (`#[serde(rename_all = "camelCase")]`, omitting `None` fields)
  - `FreshnessContractDef { pub timestamp_column: String, pub max_age_seconds: u64 }` (`#[serde(rename_all = "camelCase")]`)
  - `DatasetContractDef { pub columns: Vec<ColumnContractDef>, pub freshness: Option<FreshnessContractDef> }` (`#[serde(rename_all = "camelCase")]`, omitting `None` `freshness`)
  - Extended `DatasetDef`: adds `#[serde(default, skip_serializing_if = "Option::is_none")] pub contract: Option<DatasetContractDef>`.
  - Normalization rules in `AssetPayload::validate_and_normalize`:
    - When `contract` is `Some(c)`: `c.columns` MUST be non-empty; each `col.name` trimmed non-empty with case-insensitive uniqueness check (`duplicate contract column '<name>'` → `BiError::Validation`); `c.columns` sorted by `cmp_utf16(&a.name, &b.name)`; `accepted_values` if `Some` MUST be non-empty with trimmed strings; `freshness` if `Some` MUST have trimmed non-empty `timestamp_column` and `max_age_seconds > 0`.
  - Diff/blame projection in `diff_blame::project_for_diff_blame`:
    - For `AssetKind::Dataset`, if top-level `"contract"` object has `"columns"` array, replace `"columns"` with `project_keyed_array(columns, "name")?` so paths become `/contract/columns/<name>/unique`, `/contract/columns/<name>/expectedType`, etc.

- [ ] **Step 1: Write failing unit tests in `calma/crates/calma-bi/src/models.rs` and `diff_blame.rs`**

Cover (`AC-10`):
1. A Spec 01 `DatasetDef` with `contract: None` produces the exact same canonical JCS string and SHA-256 `blob_hash` before and after the struct change (`{"connectorId":"c1","name":"Orders","sql":"SELECT id FROM orders"}`).
2. Reordering `contract.columns` (`[status, order_id]` vs `[order_id, status]`) normalizes to the identical JCS string and `blob_hash`; duplicate column names (`order_id` and `ORDER_ID`) or `max_age_seconds: 0` fail with `BiError::Validation`.
3. Diffing commit `C2` (`order_id.unique = true`) → `C3` (`order_id.unique = false`) produces `/contract/columns/order_id/unique` (`before: true, after: false`), and `compute_asset_blame` attributes `/contract/columns/order_id/unique` to `C3` while keeping `/contract/columns/status/expectedType` attributed to `C2`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd calma && cargo test -p calma-bi`
Expected: FAIL (`DatasetContractDef` not defined).

- [ ] **Step 3: Implement `DatasetContractDef` normalization and diff/blame projection in `calma-bi`**

Keep `skip_serializing_if = "Option::is_none"` on every optional field so canonical JSON stays minimal and deterministic.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd calma && cargo test -p calma-bi`
Expected: PASS (all existing Spec 01 `calma-bi` tests + new `AC-10` contract tests green).

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-bi
git commit -m "feat(calma-bi): Spec 02 M1 — VCS-tracked DatasetContractDef with stable-ID diff and blame"
```

---

### Task 3: New Crate `calma-dbt` — Safe Bundle Extractor, `local_path` Guard & Native Artifact Parser

**Files:**
- Modify: `calma/Cargo.toml`
- Create: `calma/crates/calma-dbt/Cargo.toml`
- Create: `calma/crates/calma-dbt/src/lib.rs`
- Create: `calma/crates/calma-dbt/src/error.rs`
- Create: `calma/crates/calma-dbt/src/bundle.rs`
- Create: `calma/crates/calma-dbt/src/local_path.rs`
- Create: `calma/crates/calma-dbt/src/artifacts.rs`
- Test: `calma/crates/calma-dbt/tests/m1_dbt_unit_tests.rs`

**Interfaces:**
- Consumes: `calma_core::{ApiError, ErrorCode}`, `calma_store::{DbtNodeColumnRecord, DbtNodeRecord, DbtResourceType, DbtRunNodeResultRecord}`, `flate2`, `tar`, `zip`, `serde_norway`, `sha2`.
- Produces:
  - Constants: `MAX_BUNDLE_UNCOMPRESSED_BYTES: u64 = 262_144_000` (250 MiB, `EC-3`), `MAX_BUNDLE_FILES: usize = 5_000` (`EC-3`), `MAX_ARTIFACT_BYTES: usize = 52_428_800` (50 MiB, `NFR-3`).
  - `ExtractedBundleInfo { pub bundle_hash: String, pub dbt_project_name: String, pub file_count: usize, pub stripped_profiles_yml: bool }`
  - `extract_dbt_bundle(archive_bytes: &[u8], file_name_hint: Option<&str>, dest_dir: &Path) -> Result<ExtractedBundleInfo, DbtError>`:
    - Auto-detects `.zip` (`PK\x03\x04`) vs `.tar.gz` (`\x1f\x8b` / `.tgz` / `.tar.gz`).
    - Extracts into a sibling temp staging directory first, enforcing `io::Read::take` against remaining `MAX_BUNDLE_UNCOMPRESSED_BYTES` budget (Review Focus #1 → `DbtError::ByteLimitExceeded` / HTTP `413` + temp cleanup), `MAX_BUNDLE_FILES`, normal relative `Component::Normal` path segments only (supporting archives wrapped in a single top-level folder if `dbt_project.yml` sits one directory down, normalizing root to where `dbt_project.yml` lives), rejecting symlinks/hardlinks/special entries, rejecting `models/**/*.py` (`OS-2`), stripping any `profiles.yml`, parsing `dbt_project.yml` `name`, computing deterministic SHA-256 `bundle_hash`, and atomically swapping into `dest_dir`.
  - `ValidatedLocalProject { pub canonical_dir: PathBuf, pub dbt_project_name: String }`
  - `validate_local_project_dir(projects_root: Option<&Path>, raw_path: &str) -> Result<ValidatedLocalProject, DbtError>`:
    - Fails closed (`DbtError::Validation`) when `projects_root` is `None`, canonicalizes both paths, verifies strict `canonical_dir.starts_with(&canonical_root)`, recursively walks entries via `fs::symlink_metadata` rejecting any symlink whose canonical target escapes `canonical_root` (Review Focus #2) and any `models/**/*.py`, and parses `dbt_project.yml` `name`.
  - `ParsedManifest { pub manifest_hash: String, pub schema_version: String, pub nodes: Vec<DbtNodeRecord>, pub columns: Vec<DbtNodeColumnRecord> }`
  - `parse_manifest_json(project_id: &str, bytes: &[u8], updated_at: &str) -> Result<ParsedManifest, DbtError>`:
    - Enforces `bytes.len() <= MAX_ARTIFACT_BYTES` (`413`), checks `metadata.dbt_schema_version` ends with `/dbt/manifest/v10.json`, `/v11.json`, or `/v12.json` (else `DbtError::UnsupportedArtifactVersion` → `400 UNSUPPORTED_DBT_ARTIFACT_VERSION`), parses `nodes` (`model`, `seed`, `snapshot`, `test`) and `sources`, synthesizes column constraints (`not_null`, `is_unique`, `accepted_values_json`) from both `columns[*].constraints` and attached generic `test.*` nodes (Review Focus #3).
  - `parse_run_results_json(run_id: &str, bytes: &[u8], redact_secrets: &[&str]) -> Result<Vec<DbtRunNodeResultRecord>, DbtError>`:
    - Enforces `bytes.len() <= MAX_ARTIFACT_BYTES`, checks `metadata.dbt_schema_version` ends with `/dbt/run-results/v4.json`, `/v5.json`, or `/v6.json` (else `UnsupportedArtifactVersion`), maps `execution_time` (seconds `f64` → `execution_time_ms: i64`), `adapter_response.rows_affected`, `failures`, and redacts secrets in `message`.

- [ ] **Step 1: Scaffold `calma-dbt` and write failing unit tests in `calma/crates/calma-dbt/tests/m1_dbt_unit_tests.rs`**

Cover:
1. Valid `.tar.gz` and `.zip` bundles (both flat root and single top-level directory wrapper) extract cleanly, strip embedded `profiles.yml`, parse `dbt_project.yml` `name`, and produce identical `bundle_hash` regardless of archive entry order.
2. Malicious archives containing `../escape.sql`, absolute `/etc/passwd`, tar symlink entry, `models/train.py`, or missing `dbt_project.yml` fail with `400 VALIDATION_ERROR` (`AC-2`).
3. Decompression bomb `.zip` whose uncompressed stream exceeds limit fails mid-stream with `413 BYTE_LIMIT_EXCEEDED` and leaves zero temp files behind (Review Focus #1, `EC-3`).
4. `validate_local_project_dir` rejects unset `projects_root`, `../` escape, and inner symlink `models/leak.sql -> /etc/hostname` (Review Focus #2, `AC-2`).
5. `parse_manifest_json` + `parse_run_results_json` parse a realistic `dbt-core` v12 `manifest.json` + v6 `run_results.json` fixture (2 sources, 4 models, 5 columns with attached `test.pkg.not_null_*`, `test.pkg.unique_*`, `test.pkg.accepted_values_*`, plus 1 `contract.enforced: true` model and 1 failed test — Review Focus #3 & `AC-6`), redact secret substrings in failure messages, and reject `manifest/v99.json` & `run-results/v99.json` with `UNSUPPORTED_DBT_ARTIFACT_VERSION`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd calma && cargo test -p calma-dbt --test m1_dbt_unit_tests`
Expected: FAIL (unimplemented functions).

- [ ] **Step 3: Implement `bundle.rs`, `local_path.rs`, `artifacts.rs`, and `error.rs` in `calma-dbt`**

Follow the exact bounds and error mappings in Interfaces.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd calma && cargo test -p calma-dbt --test m1_dbt_unit_tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add calma/Cargo.toml calma/Cargo.lock calma/crates/calma-dbt
git commit -m "feat(calma-dbt): Spec 02 M1 — safe bundle extractor, local_path guard, and manifest/run_results parser"
```

---

### Task 4: Warehouse-Executed SQL Data Contract Engine (`calma-dbt::contracts`)

**Files:**
- Create: `calma/crates/calma-dbt/src/contracts.rs`
- Modify: `calma/crates/calma-dbt/src/lib.rs`
- Modify: `calma/crates/calma-dbt/Cargo.toml` (depend on `calma-bi`, `calma-connector`)
- Modify: `calma/crates/calma-dbt/tests/m1_dbt_unit_tests.rs`

**Interfaces:**
- Consumes: `calma_bi::{ColumnContractDef, ContractColumnType, DatasetContractDef, FreshnessContractDef}`, `calma_connector::{guard_query, ConnectorEngine, EngineContext, SqlDialect}`, `calma_core::QueryCaps`, `calma_store::{ContractCheckRunRecord, ContractTargetType, ContractViolationRecord, DbtNodeColumnRecord, DbtNodeRecord}`.
- Produces:
  - `normalize_arrow_type_family(arrow_type: &str, raw_db_type_hint: Option<&str>) -> Option<ContractColumnType>`:
    - Unwraps `Dictionary(_, inner)` and `Nullable(...)`, mapping `Boolean` → `Boolean`, `Int8|Int16|Int32|Int64|UInt8|UInt16|UInt32|UInt64` → `Int64`, `Float16|Float32|Float64` → `Float64`, `Decimal128(..)|Decimal256(..)` → `Decimal`, `Date32|Date64` → `Date`, `Timestamp(..)` → `Timestamp`, `FixedSizeBinary(16)` (or `Utf8` when `raw_db_type_hint` is `uuid`) → `Uuid`, `Utf8|LargeUtf8|Utf8View` (with `json`/`jsonb` hint → `Json`, else `String`) (Review Focus #4).
  - `synthesize_dbt_model_contract(node: &DbtNodeRecord, columns: &[DbtNodeColumnRecord]) -> Result<DatasetContractDef, DbtError>`:
    - Converts declared `dbt_node_columns` (`data_type`, `not_null`, `is_unique`, `accepted_values_json`) into `DatasetContractDef` (failing with `400 VALIDATION_ERROR` if the `dbt` model has zero declared columns/constraints to check).
  - `evaluate_sql_contract(engine: &dyn ConnectorEngine, ctx: &EngineContext<'_>, dialect: SqlDialect, relation_sql: &str, contract: &DatasetContractDef, caps: &QueryCaps) -> Result<(bool, i64, Vec<ContractViolationRecord>, u64), DbtError>`:
    1. Guards `relation_sql` with `calma_connector::guard_query(dialect, relation_sql, ctx.tables, true)` (`NFR-4`).
    2. Executes `SELECT * FROM (<relation_sql>) AS _calma_probe LIMIT 0` via `engine.execute(ctx, ..., caps)` to obtain live `(col_name, arrow_type)` and enforce host allowlist (`EC-9`).
    3. Compares contract columns case-insensitively against live probe columns, emitting `missing_column` and `incompatible_type` violations (allowing `Uuid`/`Json` over `Utf8` when underlying engine transfers UUID/JSON as Arrow `Utf8`).
    4. For all present & type-compatible columns (plus `freshness`), builds and guards a single read-only aggregate `SELECT`:
       - `COUNT(*) AS _calma_total`
       - `COALESCE(SUM(CASE WHEN <qcol> IS NULL THEN 1 ELSE 0 END), 0)` when `!col.nullable` (`null_violation`)
       - `COUNT(<qcol>) - COUNT(DISTINCT <qcol>)` when `col.unique == Some(true)` (Review Focus #5, `uniqueness_violation`)
       - `COALESCE(SUM(CASE WHEN <qcol> IS NOT NULL AND CAST(<qcol> AS <text_type>) NOT IN (<escaped_literals>) THEN 1 ELSE 0 END), 0)` when `col.accepted_values` is `Some` (`accepted_values_violation`)
       - `MAX(<q_ts_col>)` when `contract.freshness` is `Some`, comparing age against `Utc::now()` (`freshness_violation`, including `actual: "no_rows"` when `_calma_total == 0` per `EC-11`).

- [ ] **Step 1: Write failing contract engine tests in `calma/crates/calma-dbt/tests/m1_dbt_unit_tests.rs`**

Cover (`AC-11`, `EC-11`, Review Focus #4 & #5):
1. Arrow type family normalization covers ClickHouse `Dictionary(Int32, Utf8)`, `Decimal128(18, 2)`, PostgreSQL `Timestamp(Microsecond, Some("UTC"))`, and UUID/JSON hints.
2. Against a real `LocalFileEngine` (Apache DataFusion) Parquet table with **15,000 rows** where row #14,999 has `status = "chargeback"` and duplicate `order_id = 42` while nullable unique column `coupon_code` has 14,990 `NULL`s:
   - `coupon_code` passes uniqueness (`NULL`s are not counted as duplicates — Review Focus #5).
   - `order_id` fails with `uniqueness_violation` (`violation_count == 1`).
   - `status` fails with `accepted_values_violation` (`violation_count == 1`).
3. Against a 0-row Parquet table (`EC-11`): `nullable: false`, `unique: true`, and `accepted_values` pass with `row_count_checked == 0`, while `freshness` fails with `freshness_violation` (`actual == "no_rows"`), and a missing column still fails with `missing_column`.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd calma && cargo test -p calma-dbt --test m1_dbt_unit_tests`
Expected: FAIL (`contracts` module missing).

- [ ] **Step 3: Implement `calma/crates/calma-dbt/src/contracts.rs`**

Ensure dialect-accurate identifier quoting (`"` for Postgres/DataFusion, `` ` `` for ClickHouse) and run `guard_query(..., /* is_admin = */ true)` on every generated contract SQL string before calling `engine.execute`.

- [ ] **Step 4: Run tests to verify pass**

Run: `cd calma && cargo test -p calma-dbt --test m1_dbt_unit_tests`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-dbt
git commit -m "feat(calma-dbt): Spec 02 M1 — warehouse-executed SQL data contract engine"
```

---

### Task 5: `calma-api` M1 HTTP Routes, Connector Delete Guard & Real-Container AC Tests

**Files:**
- Modify: `calma/crates/calma-api/Cargo.toml`
- Create: `calma/crates/calma-api/src/routes/dbt.rs`
- Create: `calma/crates/calma-api/src/routes/contracts.rs`
- Modify: `calma/crates/calma-api/src/routes/connectors.rs`
- Modify: `calma/crates/calma-api/src/routes/mod.rs`
- Create: `calma/crates/calma-api/tests/spec02_api_tests.rs`
- Create: `calma/crates/calma-api/tests/spec02_container_tests.rs`
- Modify: `.github/workflows/ci.yml`

**Interfaces:**
- Consumes: `DbtRepo`, `ContractRepo`, `WorkspaceRepo`, `ConnectorRepo`, `AuditRepo`, `calma_dbt::{extract_dbt_bundle, validate_local_project_dir, parse_manifest_json, parse_run_results_json, evaluate_sql_contract, synthesize_dbt_model_contract}`.
- Produces:
  - Updated `DELETE /api/v1/connectors/{id}` (`connectors.rs`): queries `store.list_dbt_projects_for_connector(&id)` alongside `syncPipelineIds` and `datasetIds`, returning `409 Conflict` with `"dbtProjectIds"` in `error.details` when non-empty (`FR-1`, `AC-2`).
  - `routes/dbt.rs` (mounted under `writer_routes` with `DefaultBodyLimit::disable()` on `/bundle` and `/artifacts`, enforcing explicit streaming caps in handlers):
    - `GET /api/v1/dbt-projects`
    - `POST /api/v1/dbt-projects` (`targetConnectorId` must exist and be `postgres` or `clickhouse`; `local_path` requires `auth.user.role == UserRole::Admin` else `403 FORBIDDEN` + `validate_local_project_dir`; `allowNetworkPackages: true` requires `Admin` else `403`; logs `dbt_project.create` in `audit_events`)
    - `GET /api/v1/dbt-projects/{id}`
    - `PATCH /api/v1/dbt-projects/{id}` (logs `dbt_project.update`)
    - `DELETE /api/v1/dbt-projects/{id}` (cleans up `CALMA_DATA_DIR/dbt/projects/<id>`, logs `dbt_project.delete`)
    - `POST /api/v1/dbt-projects/{id}/bundle` (`managed_bundle` only; streams upload capped at `config.max_upload_bytes`, runs `extract_dbt_bundle`, updates `bundle_hash` & `dbt_project_name`, logs `dbt_project.upload_bundle`)
    - `POST /api/v1/dbt-projects/{id}/artifacts` (streams `manifest` and optional `runResults` each capped at `50 MiB` → `413 BYTE_LIMIT_EXCEEDED`, decrypts target connector secret solely to pass as redaction slice into `parse_run_results_json`, persists via `record_artifact_import_snapshot`, logs `dbt_project.import_artifacts`)
    - `GET /api/v1/dbt-projects/{id}/nodes`
  - `routes/contracts.rs` (mounted under `writer_routes`):
    - `POST /api/v1/contracts/check` (`targetType: "dataset" | "dbt_model"`, `targetId`: dataset UUID from `HEAD` or `"<projectId>:<uniqueId>"`; executes `evaluate_sql_contract` against the backing connector, persists `ContractCheckRunRecord`, logs `contract.check` in `audit_events`, returns `ContractCheckRunDto`)
    - `GET /api/v1/contracts/checks?targetType=...&targetId=...&limit=20`

- [ ] **Step 1: Write failing API tests in `calma/crates/calma-api/tests/spec02_api_tests.rs` and `spec02_container_tests.rs`**

Cover in `spec02_api_tests.rs` (fast, non-Docker):
1. `AC-2`: rejecting `local_file` target connector (`400`), `DELETE /api/v1/connectors/{id}` blocked by `dbt_projects` (`409` with `dbtProjectIds`), `.tar.gz`/`.zip` path traversal + symlink + `models/evil.py` (`400`), `profiles.yml` stripping, `editor` `local_path` (`403`), `admin` `local_path` without/escaping `CALMA_DBT_PROJECTS_ROOT` (`400`) and valid `local_path` (`201`), plus `EC-3` zip-bomb (`413`).
2. `AC-6`: `POST /api/v1/dbt-projects/{id}/artifacts` with v12 `manifest.json` + v6 `run_results.json` → `GET /api/v1/dbt-projects/{id}/nodes` returns all sources, models, column constraints, and node run results; `manifest/v99.json` → `400 UNSUPPORTED_DBT_ARTIFACT_VERSION` leaving prior nodes intact.
3. `AC-10`: `POST /api/v1/commits` creating Dataset `D1` without contract (verifying Spec 01 blob hash stability), updating `D1` with `contract` (`C2`), Bob updating `order_id.unique` (`C3`), verifying `/api/v1/commits/diff` and `/api/v1/blame` return `/contract/columns/order_id/unique`.
4. `AC-11` + `EC-9` + `EC-11`: `POST /api/v1/contracts/check` on 15,000-row uploaded CSV/Parquet dataset catching row #14,999 violations, 0-row dataset freshness behavior (`EC-11`), allowlist revocation rejection (`EC-9`), and `GET /api/v1/contracts/checks` history.
5. `AC-13` (M1 slice): `viewer` receives `403 FORBIDDEN` on `/api/v1/dbt-projects`, `/api/v1/contracts/check`, and `/api/v1/contracts/checks`, plus CSRF `Origin` enforcement on mutating POSTs.

Cover in `spec02_container_tests.rs` (`#[ignore]`, real Docker `postgres:16-alpine` & `clickhouse/clickhouse-server:24.8`):
1. `AC-11` against real ClickHouse 24.8 LTS seeded with **15,000 rows** (including `LowCardinality(String)` and `Decimal(12, 2)`, with duplicate `order_id = 42` and invalid `status = 'chargeback'` at row #14,999) — verifies `POST /api/v1/contracts/check` returns exact violation counts and passes once offending row is fixed.
2. `AC-6` + `AC-11` against real PostgreSQL 16 for a `dbt_model` target (`targetType: "dbt_model"`, `targetId: "<projectId>:model.shop.fct_orders"`) whose contract is synthesized from imported `manifest.json` v12 constraints & generic tests.

- [ ] **Step 2: Run tests to verify failure**

Run: `cd calma && cargo test -p calma-api --test spec02_api_tests`
Expected: FAIL (routes do not exist yet).

- [ ] **Step 3: Implement `routes/dbt.rs`, `routes/contracts.rs`, `connectors.rs` 409 guard, `routes/mod.rs` wiring, and add `spec02_container_tests` step to `.github/workflows/ci.yml`**

In `.github/workflows/ci.yml` under `container-tests`, append:
```yaml
      - name: Run real-container Spec 02 M1 AC-6/AC-11 tests
        run: cargo test -p calma-api --test spec02_container_tests -- --ignored --nocapture --test-threads=1
```

- [ ] **Step 4: Run formatting, Clippy, and tests to verify pass**

Run: `cd calma && cargo fmt --check && cargo clippy -p calma-core -p calma-store -p calma-bi -p calma-dbt -p calma-api --all-targets -- -D warnings && cargo test -p calma-api --test spec02_api_tests && cargo test -p calma-api --test m1_api_tests`
Expected: PASS with zero warnings.

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-api .github/workflows/ci.yml
git commit -m "feat(calma-api): Spec 02 M1 — dbt project/artifact endpoints and warehouse contract checks"
```
