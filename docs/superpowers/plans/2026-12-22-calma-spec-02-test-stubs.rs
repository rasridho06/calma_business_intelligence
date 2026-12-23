//! Extracted TDD Red-Phase Test Stubs for Calma Spec 02 (Approved 2026-12-22)
//! Source: docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md
//!
//! Total: 13 Acceptance Criteria (AC-1..AC-13) + 12 Edge Cases (EC-1..EC-12) = 25 stubs.
//! Move each milestone's module into `calma/crates/*/tests/` as that milestone begins.
//! Every stub fails intentionally with `todo!()` until its TDD Red->Green cycle passes.

// ============================================================================
// Milestone M1 — Artifact Parser, Project Registry & Contracts (FR-1, FR-2, FR-7, FR-8, FR-12, FR-13)
// ============================================================================
#[cfg(test)]
mod m1_stubs {
    /// AC-2: `dbt` Project Registration, Connector Guard & Archive Traversal Defense (FR-1, FR-2) [M1]
    /// - **Given** an authenticated `editor` and two connectors: `pg_main` (`postgres`) and `csv_uploads` (`local_file`)
    /// - **When** the `editor` creates a `dbt` project targeting `csv_uploads`
    /// - **Then** the server rejects the request with HTTP `400` (`VALIDATION_ERROR`).
    /// - **When** the `editor` creates a `managed_bundle` project targeting `pg_main`, then attempts to delete `pg_main` via `DELETE /api/v1/connectors/{pgId}`
    /// - **Then** connector deletion is rejected with HTTP `409 Conflict` listing the blocking `dbt` project ID.
    /// - **When** the `editor` uploads a `.tar.gz` bundle containing `../escape.sql`, a symlink, or `models/evil.py`, or attempts to register a `local_path` project
    /// - **Then** the malicious archive upload is rejected with HTTP `400` (`VALIDATION_ERROR`), and the `local_path` request by an `editor` is rejected with HTTP `403 Forbidden` (and for an `admin`, rejected with HTTP `400` whenever `CALMA_DBT_PROJECTS_ROOT` is unset or the canonical path escapes `CALMA_DBT_PROJECTS_ROOT`).
    #[tokio::test]
    async fn ac_02_dbt_project_registration_connector_guard_archive_traversal_defen() {
        todo!("Implement AC-2 (FR-1, FR-2)");
    }

    /// AC-6: Native Rust `manifest.json` & `run_results.json` Parsing & Direct Import (FR-7, FR-8) [M1]
    /// - **Given** a `dbt` project and real `dbt-core` `manifest.json` (v12) and `run_results.json` (v6) artifacts containing 2 sources, 4 models (`view`, `table`, `incremental`), 5 columns with `not_null`/`unique`/`accepted_values` tests, and 1 failed test result
    /// - **When** an `editor` posts both files to `POST /api/v1/dbt-projects/{id}/artifacts` on a host without Python
    /// - **Then** the server returns HTTP `200`, persists all 2 sources, 4 models, tests, column constraints, `depends_on` references, and per-node execution timings/statuses (`pass` vs `fail`), and exposes them via `GET /api/v1/dbt-projects/{id}/nodes`.
    /// - **When** an `editor` uploads an artifact with `"dbt_schema_version": "https://schemas.getdbt.com/dbt/manifest/v99.json"`
    /// - **Then** the server rejects it with HTTP `400` and `code: "UNSUPPORTED_DBT_ARTIFACT_VERSION"` leaving existing catalog nodes intact.
    #[tokio::test]
    async fn ac_06_native_rust_manifest_json_run_results_json_parsing_direct_import() {
        todo!("Implement AC-6 (FR-7, FR-8)");
    }

    /// AC-10: VCS-Tracked Dataset Contracts Preserving Existing Blob Hashes (FR-12) [M1]
    /// - **Given** an existing Spec 01 workspace commit `C1` with Dataset `D1` (no `contract` field, blob hash `H1`)
    /// - **When** Spec 02 migrations run and `D1` is re-serialized without a `contract`
    /// - **Then** `D1`'s canonical JSON and SHA-256 blob hash equal `H1` byte-for-byte.
    /// - **When** Alice commits `C2` adding `contract` (`columns: [{name: "order_id", expectedType: "int64", nullable: false, unique: true}, {name: "status", expectedType: "string", nullable: false, acceptedValues: ["paid", "refunded"]}]`) to `D1`, and Bob commits `C3` changing `order_id.unique` to `false`
    /// - **Then** `GET /api/v1/commits/diff?from=C2&to=C3` emits the stable ID-keyed path `/contract/columns/order_id/unique` (`before: true`, `after: false`), and `GET /api/v1/blame?assetType=dataset&assetId=<D1>` attributes `/contract/columns/order_id/unique` to Bob at `C3`.
    #[tokio::test]
    async fn ac_10_vcs_tracked_dataset_contracts_preserving_existing_blob_hashes() {
        todo!("Implement AC-10 (FR-12)");
    }

    /// AC-11: Warehouse-Executed SQL Data Contract Verification (FR-13) [M1]
    /// - **Given** a ClickHouse table backing Dataset `D1` with 15,000 rows (exceeding legacy 50-row sampling), where row #14,999 has `status = 'chargeback'` and duplicate `order_id = 42`, and `D1` has the contract from AC-10
    /// - **When** an `editor` calls `POST /api/v1/contracts/check` for `D1`
    /// - **Then** Calma executes real read-only aggregate SQL against ClickHouse, returns `passed: false`, reports both `uniqueness_violation` on `order_id` (`violationCount: 1`) and `accepted_values_violation` on `status` (`violationCount: 1`), and persists the result in `contract_check_runs` (discovering violations at row #14,999 that a preview-sample check would miss).
    #[tokio::test]
    async fn ac_11_warehouse_executed_sql_data_contract_verification() {
        todo!("Implement AC-11 (FR-13)");
    }

    /// EC-3: Zip-bomb / decompression bomb on `dbt` bundle upload [M1]
    /// Archive extraction (`FR-2`) MUST enforce both compressed upload ceiling (`CALMA_MAX_UPLOAD_BYTES`) and total uncompressed byte ceiling (`<= 250 MiB`) plus maximum entry count (`<= 5,000` files); exceeding either limit MUST abort extraction, clean up the temp directory, and return HTTP `413` (`BYTE_LIMIT_EXCEEDED`).
    #[tokio::test]
    async fn ec_03_zip_bomb_decompression_bomb_on_dbt_bundle_upload() {
        todo!("Implement EC-3: Zip-bomb / decompression bomb on `dbt` bundle upload");
    }

    /// EC-11: Empty table during Data Contract Check [M1]
    /// Running `POST /api/v1/contracts/check` against a 0-row table MUST pass `nullable`, `unique`, and `acceptedValues` checks (`rowCount: 0`, `violationCount: 0`) while still enforcing schema column existence, type compatibility, and `freshness.maxAgeSeconds` (a 0-row table with `timestampColumn` freshness requirement reports `freshness_violation: "no_rows"`).
    #[tokio::test]
    async fn ec_11_empty_table_during_data_contract_check() {
        todo!("Implement EC-11: Empty table during Data Contract Check");
    }

}

// ============================================================================
// Milestone M2 — Managed `uv` `dbt-core` Runner & Worker Isolation (FR-3, FR-4, FR-5, FR-6, FR-9)
// ============================================================================
#[cfg(test)]
mod m2_stubs {
    /// AC-1: Core Platform Operates Without Python & Reports Runtime Probe (FR-3, FR-4, NFR-5) [M2]
    /// - **Given** a host environment where `CALMA_DBT_OFFLINE=true`, `CALMA_PYTHON` points to a non-existent path, and no pre-built `dbt-venv` exists
    /// - **When** `calma serve --role all` starts and an `editor` queries Spec 01 endpoints (`GET /api/v1/health`, `GET /api/v1/workspace`), calls `GET /api/v1/dbt/runtime`, imports a `manifest.json` artifact, and triggers `POST /api/v1/dbt-projects/{id}/runs`
    /// - **Then** `GET /api/v1/health` and `GET /api/v1/workspace` return HTTP `200`, `GET /api/v1/dbt/runtime` returns HTTP `200` with `available: false`, artifact import succeeds with HTTP `200`, and `POST /api/v1/dbt-projects/{id}/runs` fails explicitly with HTTP `503` and `code: "DBT_RUNTIME_UNAVAILABLE"`.
    #[tokio::test]
    async fn ac_01_core_platform_operates_without_python_reports_runtime_probe() {
        todo!("Implement AC-1 (FR-3, FR-4, NFR-5)");
    }

    /// AC-3: Real `dbt-postgres` & `dbt-clickhouse` Execution via Managed/Pinned Runtime (FR-4, FR-5, FR-9, NFR-7) [M2]
    /// - **Given** real PostgreSQL 16 (seeded with `public.raw_orders` synced to ClickHouse 24.8 LTS `analytics.raw_orders`), a `dbt` project targeting ClickHouse (and a second project targeting PostgreSQL) with staging view `stg_orders`, mart table `fct_daily_revenue`, and `not_null`/`unique` schema tests
    /// - **When** an `editor` uploads the project bundle and calls `POST /api/v1/dbt-projects/{id}/runs` with `{"command":"build"}`
    /// - **Then** the server responds HTTP `202 Accepted`, the worker executes real `dbt build`, the run reaches `status: "success"`, `fct_daily_revenue` exists as a real materialized table in the target warehouse with exact aggregated totals queryable via `POST /api/v1/query/execute`, and `data_source_tables` on the target connector automatically includes `stg_orders` and `fct_daily_revenue`.
    #[tokio::test]
    async fn ac_03_real_dbt_postgres_dbt_clickhouse_execution_via_managed_pinned_ru() {
        todo!("Implement AC-3 (FR-4, FR-5, FR-9, NFR-7)");
    }

    /// AC-4: Ephemeral Profile Secret Isolation & Child Environment Sanitization (FR-6, NFR-1) [M2]
    /// - **Given** `CALMA_MASTER_KEY` and `CALMA_BOOTSTRAP_TOKEN` are set on `calma serve`, and a `postgres` connector uses password `"SuperS3cretDbtPass!99"`
    /// - **When** a `dbt` project executes `compile` or `run` (including a model attempting to inspect or fail with the connection password in an error message)
    /// - **Then** the generated `profiles.yml` during execution contains `env_var('CALMA_DBT_TARGET_PASSWORD')` rather than `"SuperS3cretDbtPass!99"`, the child process environment does not contain `CALMA_MASTER_KEY` or `CALMA_BOOTSTRAP_TOKEN`, the ephemeral `profiles/` directory is deleted after the run finishes, and `"SuperS3cretDbtPass!99"` never appears in `calma.db`, `dbt_runs.log_tail`, or any HTTP API response.
    #[tokio::test]
    async fn ac_04_ephemeral_profile_secret_isolation_child_environment_sanitizatio() {
        todo!("Implement AC-4 (FR-6, NFR-1)");
    }

    /// AC-5: CLI Selector Sanitization & Concurrent Run Locking (FR-5) [M2]
    /// - **Given** a registered `dbt` project
    /// - **When** an `editor` calls `POST /api/v1/dbt-projects/{id}/runs` with `{"command":"run","select":"--profiles-dir=/etc"}` or `{"command":"run","select":"stg_orders; rm -rf /"}`
    /// - **Then** the server rejects the request immediately with HTTP `400` (`VALIDATION_ERROR`) before enqueueing a run.
    /// - **When** run `R1` for the project is `queued` or `running` and a second `POST /api/v1/dbt-projects/{id}/runs` arrives for the same project
    /// - **Then** the second request receives HTTP `409 Conflict` with `code: "DBT_ALREADY_RUNNING"`.
    #[tokio::test]
    async fn ac_05_cli_selector_sanitization_concurrent_run_locking() {
        todo!("Implement AC-5 (FR-5)");
    }

    /// AC-7: Subprocess Timeout, Run Cancellation & `WORKER_LOST` Lease Recovery (FR-9, NFR-4) [M2]
    /// - **Given** a `dbt` run executing a long-running query (`SELECT pg_sleep(60)`) with `timeoutSecs: 3`
    /// - **When** 3 seconds elapse
    /// - **Then** the worker terminates the entire `dbt` process group, marks the run `status: "failed"` with `errorSummary` containing `"DBT_RUN_TIMEOUT"`, and zero child Python/`dbt` processes remain alive.
    /// - **Given** a worker process crashes (`SIGKILL`) mid-run leaving a `dbt_runs` row in `status = 'running'`
    /// - **When** a worker restarts and the 30-second heartbeat lease expires
    /// - **Then** the stale run transitions to `status: "failed"` with `errorSummary: "WORKER_LOST"` and the project accepts a new run (`202 Accepted`).
    #[tokio::test]
    async fn ac_07_subprocess_timeout_run_cancellation_worker_lost_lease_recovery() {
        todo!("Implement AC-7 (FR-9, NFR-4)");
    }

    /// EC-4: `dbt test` failures during `dbt build` or `dbt test` [M2]
    /// When `dbt` exits non-zero because one or more data/schema tests failed (`status: "fail"` in `run_results.json`), the worker MUST STILL parse `manifest.json` and `run_results.json` before marking `dbt_runs.status = "failed"`, so users can see exactly which models succeeded and which tests failed in the UI.
    #[tokio::test]
    async fn ec_04_dbt_test_failures_during_dbt_build_or_dbt_test() {
        todo!("Implement EC-4: `dbt test` failures during `dbt build` or `dbt test`");
    }

    /// EC-5: Concurrent `uv` virtualenv bootstrap race [M2]
    /// If two workers or a runtime check hit an uninitialized `CALMA_DATA_DIR/dbt-venv/` simultaneously, the advisory file lock (`dbt-venv.lock`) MUST serialize provisioning so the second caller waits cleanly rather than corrupting site-packages.
    #[tokio::test]
    async fn ec_05_concurrent_uv_virtualenv_bootstrap_race() {
        todo!("Implement EC-5: Concurrent `uv` virtualenv bootstrap race");
    }

    /// EC-6: Graceful server shutdown (`SIGTERM`) during an active `dbt` run [M2]
    /// Within `CALMA_SHUTDOWN_TIMEOUT_SECS`, the worker MUST terminate the active `dbt` child process group (`SIGTERM` → `SIGKILL`) and atomically update the interrupted `dbt_runs` row to `status = "failed"`, `error_summary = "SERVER_SHUTDOWN"` before closing SQLite WAL (`NFR-6`).
    #[tokio::test]
    async fn ec_06_graceful_server_shutdown_sigterm_during_an_active_dbt_run() {
        todo!("Implement EC-6: Graceful server shutdown (`SIGTERM`) during an active `dbt` run");
    }

    /// EC-7: User-initiated cancellation of `queued` vs `running` `dbt` run [M2]
    /// Calling `POST /api/v1/dbt-runs/:runId/cancel` on a `queued` run MUST immediately transition it to `status = "cancelled"` via atomic conditional `UPDATE`; calling it on a `running` run MUST signal the worker to kill the child process group and record `status = "cancelled"`. Calling cancel on an already terminal run (`success`, `failed`, `cancelled`) MUST return HTTP `409 Conflict`.
    #[tokio::test]
    async fn ec_07_user_initiated_cancellation_of_queued_vs_running_dbt_run() {
        todo!("Implement EC-7: User-initiated cancellation of `queued` vs `running` `dbt` run");
    }

    /// EC-8: Runaway `dbt --debug` log output [M2]
    /// If a `dbt` command writes 500 MiB to stdout/stderr, the streaming reader MUST discard bytes beyond the trailing `256 KiB` ring buffer (keeping a `[...truncated <N> bytes...]` prefix marker) without buffering the full stream in RAM (`NFR-3`).
    #[tokio::test]
    async fn ec_08_runaway_dbt_debug_log_output() {
        todo!("Implement EC-8: Runaway `dbt --debug` log output");
    }

    /// EC-9: Target connector host revoked from `CALMA_CONNECTOR_HOST_ALLOWLIST` after project creation [M2]
    /// Re-checking the allowlist immediately before every `dbt` subprocess execution and contract check (`FR-6`, `FR-13`) MUST block execution with `VALIDATION_ERROR` / `FORBIDDEN` without opening a socket to the disallowed IP.
    #[tokio::test]
    async fn ec_09_target_connector_host_revoked_from_calma_connector_host_allowlis() {
        todo!("Implement EC-9: Target connector host revoked from `CALMA_CONNECTOR_HOST_ALLOWLIST` after project creation");
    }

    /// EC-10: `packages.yml` network access in offline / default mode [M2]
    /// `dbt` bundles containing `packages.yml` without vendored `dbt_packages/` MUST NOT implicitly run `dbt deps` over the internet; `dbt deps` runs only when `allowNetworkPackages = true` (`admin`-only flag) AND `CALMA_DBT_OFFLINE != true`, failing with an explicit `VALIDATION_ERROR` otherwise.
    #[tokio::test]
    async fn ec_10_packages_yml_network_access_in_offline_default_mode() {
        todo!("Implement EC-10: `packages.yml` network access in offline / default mode");
    }

}

// ============================================================================
// Milestone M3 — Unified Lineage Graph, BFS Impact & SPA Studio (FR-10, FR-11, FR-14, FR-15, FR-16)
// ============================================================================
#[cfg(test)]
mod m3_stubs {
    /// AC-8: End-to-End Unified Table & Column Lineage Graph (FR-10, FR-11) [M3]
    /// - **Given** an end-to-end pipeline: PostgreSQL `public.orders` → Sync Pipeline `orders_sync` → ClickHouse `analytics.raw_orders` → `dbt` source `raw.raw_orders` → `dbt` model `stg_orders` (`SELECT id AS order_id, amount_cents / 100.0 AS amount_usd FROM ...`) → `dbt` model `fct_sales` → BI Dataset `Sales DS` → Metric `Total USD` (`SUM(amount_usd)`) → Chart `Revenue Bar` → Dashboard `Exec Sales`
    /// - **When** an `editor` calls `GET /api/v1/lineage/graph` and `GET /api/v1/lineage/columns?nodeId=<fctSalesNodeId>`
    /// - **Then** the table lineage graph contains directed edges linking every hop from `source_table` (`public.orders`) to `dashboard` (`Exec Sales`), and column lineage traces `public.orders.amount_cents` → `analytics.raw_orders.amount_cents` (`direct`) → `stg_orders.amount_usd` (`derived`) → `Sales DS.amount_usd` → `Total USD` (`aggregated`) with `confidence: "verified"`.
    #[tokio::test]
    async fn ac_08_end_to_end_unified_table_column_lineage_graph() {
        todo!("Implement AC-8 (FR-10, FR-11)");
    }

    /// AC-9: BFS Impact Analysis Detecting Pinned Published Dashboards (FR-14) [M3]
    /// - **Given** the pipeline in AC-8 where Dashboard `Exec Sales` is published at commit `C1` (referencing column `amount_usd`), and an `editor` later commits `C2` on `main` changing `Exec Sales` draft to drop `Revenue Bar` without republishing `Exec Sales`
    /// - **When** the `editor` calls `GET /api/v1/lineage/impact?nodeId=<stgOrdersNodeId>&column=amount_usd&direction=downstream`
    /// - **Then** BFS impact analysis still flags Dashboard `Exec Sales` with `severity: "critical"` and `pinnedCommitId: "<C1>"`, because live viewers of `Exec Sales` still depend on `amount_usd` at `C1`.
    #[tokio::test]
    async fn ac_09_bfs_impact_analysis_detecting_pinned_published_dashboards() {
        todo!("Implement AC-9 (FR-14)");
    }

    /// AC-12: Interactive `dbt & Lineage` SPA Studio & Playwright E2E (FR-15) [M3]
    /// - **Given** an authenticated `editor` in Chromium at viewport `1280x720`
    /// - **When** they open the `dbt & Lineage` tab, inspect runtime status, import or build a `dbt` project, click a `dbt_model` node in the lineage graph, and trigger **Run Impact Analysis** and **Check Contract**
    /// - **Then** the UI renders the upstream/downstream lineage graph, column lineage drawer, contract check badge (`PASSED` / `VIOLATED`), and critical published-dashboard impact warnings with zero console errors.
    #[tokio::test]
    async fn ac_12_interactive_dbt_lineage_spa_studio_playwright_e2e() {
        todo!("Implement AC-12 (FR-15)");
    }

    /// AC-13: Strict Viewer Role Prohibition on `dbt`, Lineage & Contracts (FR-16) [M3]
    /// - **Given** an authenticated user with role `"viewer"`
    /// - **When** they request `GET /api/v1/dbt/runtime`, `GET /api/v1/dbt-projects`, `POST /api/v1/dbt-projects/{id}/runs`, `GET /api/v1/lineage/graph`, `GET /api/v1/lineage/impact`, or `POST /api/v1/contracts/check`
    /// - **Then** every endpoint responds with HTTP `403 Forbidden`, while published dashboard rendering (`POST /api/v1/dashboards/{id}/charts/{chartId}/data`) continues returning HTTP `200`.
    /// ---
    #[tokio::test]
    async fn ac_13_strict_viewer_role_prohibition_on_dbt_lineage_contracts() {
        todo!("Implement AC-13 (FR-16)");
    }

    /// EC-1: Uncompiled Jinja in `manifest.json` (`dbt parse` without `compile`) [M3]
    /// When `compiled_code` is `null` and `raw_code` contains `{{ ref(...) }}` or `{% ... %}`, table-level lineage MUST still be built accurately from `manifest.json` `depends_on.nodes` (`confidence: "verified"`), while column-level lineage for that node MUST return `columnLineageStatus: "uncompiled"` instead of failing or emitting bogus regex guesses.
    #[tokio::test]
    async fn ec_01_uncompiled_jinja_in_manifest_json_dbt_parse_without_compile() {
        todo!("Implement EC-1: Uncompiled Jinja in `manifest.json` (`dbt parse` without `compile`)");
    }

    /// EC-2: Cyclic references in malformed external `manifest.json` or self-referencing SQL [M3]
    /// Both lineage graph construction and BFS impact traversal (`FR-14`) MUST maintain a `visited` set so a cycle (`A → B → A`) terminates deterministically in `O(V + E)` without infinite recursion or stack overflow.
    #[tokio::test]
    async fn ec_02_cyclic_references_in_malformed_external_manifest_json_or_self_re() {
        todo!("Implement EC-2: Cyclic references in malformed external `manifest.json` or self-referencing SQL");
    }

    /// EC-12: Dataset SQL referencing an unmaterialized `dbt` model [M3]
    /// Before the first `dbt run`, a BI Dataset referencing `analytics.fct_sales` MAY exist in `manifest.json` lineage (`dbt_model` → `dataset` matched by relation identifier) even while `data_source_tables` does not yet contain `fct_sales`; the lineage node MUST render with `materializedInWarehouse: false`.
    #[tokio::test]
    async fn ec_12_dataset_sql_referencing_an_unmaterialized_dbt_model() {
        todo!("Implement EC-12: Dataset SQL referencing an unmaterialized `dbt` model");
    }

}
