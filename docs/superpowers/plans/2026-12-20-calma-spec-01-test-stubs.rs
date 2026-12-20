//! Extracted TDD Red-Phase Test Stubs for Calma Spec 01 (v2, Approved 2026-12-20)
//! Source: docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md
//!
//! Total: 15 Acceptance Criteria (AC-1..AC-15) + 14 Edge Cases (EC-1..EC-14) = 29 stubs.
//! Move each milestone's module into `calma/crates/*/tests/` as that milestone begins.
//! Every stub fails intentionally with `todo!()` until its TDD Red->Green cycle passes.

// ============================================================================
// Milestone M1 — Runtime & Security Core (FR-1..FR-5, NFR-11)
// ============================================================================
#[cfg(test)]
mod m1_stubs {
    /// AC-1: Single-Binary Startup, Embedded SPA, Backup & Graceful Shutdown (FR-1, FR-2, NFR-11) [M1]
    /// - **Given** a fresh Linux environment with no Node.js process running and valid `CALMA_MASTER_KEY` and `CALMA_CONNECTOR_HOST_ALLOWLIST`
    /// - **When** the operator executes `calma serve --role all --port 8080`
    /// - **Then** SQLite WAL migrations complete automatically, `GET /api/v1/health` returns HTTP `200` with `{"status":"ok","db":"ok"}`, and `GET /` serves the embedded React SPA HTML (`Content-Type: text/html`).
    /// - **When** the operator runs `calma backup --output /tmp/calma-backup.db` while `calma serve` is online and then sends `SIGTERM` to `calma serve`
    /// - **Then** `/tmp/calma-backup.db` passes SQLite `PRAGMA integrity_check` with `"ok"`, and `calma serve` drains and exits with code `0` within 10 seconds.
    #[tokio::test]
    async fn ac_01_single_binary_startup_embedded_spa_backup_graceful_shutdown() {
        todo!("Implement AC-1 (FR-1, FR-2, NFR-11)");
    }

    /// AC-2: Fail-Closed Production Config & Secret Encryption (FR-3, FR-6) [M1]
    /// - **Given** `CALMA_ENV=production` and either `CALMA_MASTER_KEY` is unset/not 32 bytes or `CALMA_CONNECTOR_HOST_ALLOWLIST` is unset/empty
    /// - **When** `calma serve` starts
    /// - **Then** the process exits non-zero with a clear configuration error and does not bind the HTTP port.
    /// - **Given** a valid `CALMA_MASTER_KEY` and an authenticated `admin` creates a `postgres` connector with password `"s3cr3t-pg-pass"`
    /// - **When** inspecting the SQLite `connectors` table and the HTTP response of `GET /api/v1/connectors`
    /// - **Then** the database stores ciphertext with a random nonce (plaintext `"s3cr3t-pg-pass"` is absent) and the API response omits the password field (`hasPassword: true`).
    #[tokio::test]
    async fn ac_02_fail_closed_production_config_secret_encryption() {
        todo!("Implement AC-2 (FR-3, FR-6)");
    }

    /// AC-3: First-Run Admin Bootstrap Without Hardcoded Password (FR-4, FR-5) [M1]
    /// - **Given** an empty `users` table
    /// - **When** an unauthenticated caller requests `GET /api/v1/connectors` or attempts login with legacy `admin@lentera.io` / `admin123`
    /// - **Then** the server responds with HTTP `401`.
    /// - **When** the operator creates an admin via `calma bootstrap-admin --email ops@example.com --password <strong-password>` and logs in via `POST /api/v1/auth/login`
    /// - **Then** the password is stored as an `argon2id` hash, an `HttpOnly` session cookie is issued, and subsequent requests to `GET /api/v1/auth/me` return role `"admin"`.
    #[tokio::test]
    async fn ac_03_first_run_admin_bootstrap_without_hardcoded_password() {
        todo!("Implement AC-3 (FR-4, FR-5)");
    }

    /// AC-4: RBAC Enforcement for Viewer Role (FR-4, FR-6, FR-9, FR-15, FR-18) [M1 (auth) + M4 (full)]
    /// - **Given** an authenticated user with role `"viewer"`
    /// - **When** they call `GET /api/v1/dashboards` or `POST /api/v1/dashboards/:id/charts/:chartId/data` for a published dashboard
    /// - **Then** the server returns HTTP `200`, and the dashboard list contains only dashboards with a non-null `published_commit_id`.
    /// - **When** they call `POST /api/v1/query/execute`, `POST /api/v1/connectors`, `POST /api/v1/sync-pipelines`, `GET /api/v1/commits`, or `POST /api/v1/commits`
    /// - **Then** the server returns HTTP `403 Forbidden`.
    #[tokio::test]
    async fn ac_04_rbac_enforcement_for_viewer_role() {
        todo!("Implement AC-4 (FR-4, FR-6, FR-9, FR-15, FR-18)");
    }

    /// EC-2: Invalid or rotated `CALMA_MASTER_KEY` [M1]
    /// Attempting to decrypt stored connector secrets with a mismatched key MUST return HTTP `500` with `SECRET_DECRYPTION_FAILED` without logging ciphertext/key material or crashing the server.
    #[tokio::test]
    async fn ec_02_invalid_or_rotated_calma_master_key() {
        todo!("Implement EC-2: Invalid or rotated `CALMA_MASTER_KEY`");
    }

    /// EC-8: SQLite busy lock contention [M1]
    /// `sqlx` SQLite connections MUST configure `journal_mode=WAL`, `foreign_keys=ON`, and `busy_timeout=5000`.
    #[tokio::test]
    async fn ec_08_sqlite_busy_lock_contention() {
        todo!("Implement EC-8: SQLite busy lock contention");
    }

    /// EC-9: Cross-origin / CSRF protection [M1]
    /// Mutating cookie-authenticated endpoints MUST reject requests whose `Origin` (or `Referer` when `Origin` is absent) does not match the server's own origin or an entry in `CALMA_ALLOWED_ORIGINS`. The check is on by default; requests without either header are rejected.
    #[tokio::test]
    async fn ec_09_cross_origin_csrf_protection() {
        todo!("Implement EC-9: Cross-origin / CSRF protection");
    }

    /// EC-12: Login brute force [M1]
    /// The 6th failed login for the same email or IP within 15 minutes MUST return HTTP `429` (`RATE_LIMITED`) with a `Retry-After` header, even if the password is correct.
    #[tokio::test]
    async fn ec_12_login_brute_force() {
        todo!("Implement EC-12: Login brute force");
    }

}

// ============================================================================
// Milestone M2 — Connectors & Query Plane (FR-6..FR-10a)
// ============================================================================
#[cfg(test)]
mod m2_stubs {
    /// AC-5: Real PostgreSQL and ClickHouse Connector Test & Audit (FR-6, FR-7) [M2]
    /// - **Given** a reachable PostgreSQL instance with table `public.orders` and a reachable ClickHouse HTTP(S) instance with table `analytics.events`
    /// - **When** an `editor` calls `POST /api/v1/connectors/{id}/test`
    /// - **Then** real schemas, table names, and column types are persisted in `data_source_tables` with `is_queryable = true`, `status: "connected"` is returned, and connector creation/update is logged in `audit_events`.
    /// - **When** an `editor` tests a connector pointing to an unreachable host or invalid password
    /// - **Then** the server returns HTTP `200` with `success: false`, persists `status: "error"`, includes the real connection/auth error message, and returns zero mock/demo tables.
    #[tokio::test]
    async fn ac_05_real_postgresql_and_clickhouse_connector_test_audit() {
        todo!("Implement AC-5 (FR-6, FR-7)");
    }

    /// AC-6: Multi-Table Streaming CSV/Parquet Ingestion via DataFusion (FR-8) [M2]
    /// - **Given** an `editor` uploads a 10,000-row CSV file via `POST /api/v1/connectors/upload` creating a `local_file` connector, then uploads a second CSV passing that `connectorId`
    /// - **When** both ingestions complete
    /// - **Then** both Parquet files exist in `CALMA_DATA_DIR/parquet/`, both tables are registered under the same `local_file` connector in `data_source_tables` with inferred Arrow types, and the first table reports `rowCount: 10000`.
    #[tokio::test]
    async fn ac_06_multi_table_streaming_csv_parquet_ingestion_via_datafusion() {
        todo!("Implement AC-6 (FR-8)");
    }

    /// AC-7: Guarded Read-Only SQL Query Execution & Table Toggle (FR-9, FR-10) [M2]
    /// - **Given** a connected `postgres`, `clickhouse`, or `local_file` connector
    /// - **When** an `editor` submits `SELECT count(*) AS cnt FROM orders` via `POST /api/v1/query/execute`
    /// - **Then** the server returns HTTP `200` with `columns`, `rows`, `rowCount`, and `elapsedMs`.
    /// - **When** an `editor` submits `DROP TABLE orders`, `SELECT 1; DELETE FROM orders`, or `EXPLAIN ANALYZE DELETE FROM orders`
    /// - **Then** the server rejects the request with HTTP `400` and `code: "QUERY_NOT_READ_ONLY"` without forwarding the SQL.
    /// - **When** an `admin` sets `is_queryable = false` on `orders` and an `editor` queries `orders`
    /// - **Then** the server returns HTTP `403 Forbidden`.
    #[tokio::test]
    async fn ac_07_guarded_read_only_sql_query_execution_table_toggle() {
        todo!("Implement AC-7 (FR-9, FR-10)");
    }

    /// AC-13: Query Plane Defense in Depth (FR-10a) [M2]
    /// - **Given** a connected `clickhouse` connector and a connected `postgres` connector
    /// - **When** an `editor` submits `SELECT * FROM url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')` to ClickHouse, or `SELECT pg_read_file('/etc/passwd')` to PostgreSQL
    /// - **Then** the server returns HTTP `400` with `code: "QUERY_NOT_READ_ONLY"` and forwards nothing.
    /// - **When** an `editor` submits SQL that the connector dialect cannot parse
    /// - **Then** the server returns HTTP `400` (`QUERY_NOT_READ_ONLY`), failing closed.
    /// - **When** an `editor` commits a Metric with `expression: "SUM(x)) ; DROP TABLE orders --"`
    /// - **Then** `POST /api/v1/commits` returns HTTP `400` (`QUERY_NOT_READ_ONLY`) and no commit is created.
    #[tokio::test]
    async fn ac_13_query_plane_defense_in_depth() {
        todo!("Implement AC-13 (FR-10a)");
    }

    /// EC-4: Oversized or malformed CSV upload [M2]
    /// Exceeding `maxUploadBytes` MUST abort streaming with HTTP `413` and delete partial temp files; malformed UTF-8 or invalid CSV syntax MUST return HTTP `400` with line-level parse error details.
    #[tokio::test]
    async fn ec_04_oversized_or_malformed_csv_upload() {
        todo!("Implement EC-4: Oversized or malformed CSV upload");
    }

    /// EC-5: Slow or runaway SQL query [M2]
    /// Exceeding `timeout_ms` or `max_bytes` MUST cancel the underlying execution stream, release connection resources, and return HTTP `408` (`QUERY_TIMEOUT`) or `413` (`BYTE_LIMIT_EXCEEDED`).
    #[tokio::test]
    async fn ec_05_slow_or_runaway_sql_query() {
        todo!("Implement EC-5: Slow or runaway SQL query");
    }

    /// EC-13: Connector host outside allowlist [M2]
    /// With `CALMA_CONNECTOR_HOST_ALLOWLIST=10.20.0.0/16`, a connector pointing to a hostname that resolves to `127.0.0.1` MUST be rejected with `400` (`VALIDATION_ERROR`) before any socket is opened.
    #[tokio::test]
    async fn ec_13_connector_host_outside_allowlist() {
        todo!("Implement EC-13: Connector host outside allowlist");
    }

}

// ============================================================================
// Milestone M3 — Sync Engine (FR-11..FR-13, FR-19)
// ============================================================================
#[cfg(test)]
mod m3_stubs {
    /// AC-8: Idempotent Async Arrow Sync PostgreSQL → ClickHouse (FR-11, FR-12) [M3]
    /// - **Given** a PostgreSQL table `orders` with 25,000 rows (`id` PK, monotonic `updated_at` cursor) and a sync pipeline targeting a non-existent ClickHouse table `raw_orders`
    /// - **When** an `editor` calls `POST /api/v1/sync-pipelines/{id}/run`
    /// - **Then** the server responds HTTP `202 Accepted` with `status: "queued"`, auto-creates `raw_orders` with `ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (id)`, streams all 25,000 rows in Arrow batches, finishes with `status: "success"`, `rowsRead: 25000`, `rowsWritten: 25000`, and advances `lastCursorValue` to max `updated_at`.
    /// - **When** 500 new rows are inserted (including rows sharing the boundary `updated_at`) and the pipeline runs again
    /// - **Then** `FINAL` row count in `raw_orders` equals exactly `25500` with zero duplicates.
    /// - **When** a `full_snapshot` run executes against `raw_orders`
    /// - **Then** data writes to a staging table and swaps atomically via `EXCHANGE TABLES`.
    #[tokio::test]
    async fn ac_08_idempotent_async_arrow_sync_postgresql_clickhouse() {
        todo!("Implement AC-8 (FR-11, FR-12)");
    }

    /// AC-9: Sync Schema Drift Protection (FR-13) [M3]
    /// - **Given** a sync pipeline configured with `schemaPolicy: "pause_and_warn"`
    /// - **When** a source column in PostgreSQL changes type incompatibly (`INTEGER` → `TEXT`) or is dropped before the next run
    /// - **Then** the sync run halts with `status: "paused_schema_drift"`, leaves existing target data and `lastCursorValue` intact, and surfaces the exact column drift details in `errorSummary`.
    #[tokio::test]
    async fn ac_09_sync_schema_drift_protection() {
        todo!("Implement AC-9 (FR-13)");
    }

    /// AC-14: Late-Commit Lookback & Worker Crash Recovery (FR-12, FR-19) [M3]
    /// - **Given** an incremental `timestamp` pipeline with `cursorLookback = 5 minutes` whose last run advanced the cursor to `T`
    /// - **When** a long PostgreSQL transaction commits a row with `updated_at = T - 2 minutes` after that run, and the pipeline runs again
    /// - **Then** the row is present in the target, and the `FINAL` count shows no duplicates of previously synced rows.
    /// - **Given** a worker process is killed (`SIGKILL`) while a run is `running`
    /// - **When** a worker restarts and the heartbeat timeout elapses
    /// - **Then** the run is marked `failed` with `errorSummary: "WORKER_LOST"`, `lastCursorValue` is unchanged, and `POST /api/v1/sync-pipelines/{id}/run` returns `202` instead of `409`.
    #[tokio::test]
    async fn ac_14_late_commit_lookback_worker_crash_recovery() {
        todo!("Implement AC-14 (FR-12, FR-19)");
    }

    /// EC-1: Target write fails mid-sync [M3]
    /// When ClickHouse disconnects after batch 2 of 5, the run MUST mark `status: "failed"`, keep `lastCursorValue` unchanged, and rely on `ReplacingMergeTree(_calma_version, _calma_is_deleted)` so the next retry deduplicates batches 1–2 cleanly without double-counting.
    #[tokio::test]
    async fn ec_01_target_write_fails_mid_sync() {
        todo!("Implement EC-1: Target write fails mid-sync");
    }

    /// EC-6: Empty source table during sync [M3]
    /// Syncing a PostgreSQL table with 0 rows MUST succeed with `rowsRead: 0`, `rowsWritten: 0`, without resetting `lastCursorValue`.
    #[tokio::test]
    async fn ec_06_empty_source_table_during_sync() {
        todo!("Implement EC-6: Empty source table during sync");
    }

    /// EC-10: Concurrent sync trigger [M3]
    /// Calling `POST /api/v1/sync-pipelines/:id/run` while another run for the same pipeline is `queued` or `running` MUST return HTTP `409 Conflict` (`SYNC_ALREADY_RUNNING`).
    #[tokio::test]
    async fn ec_10_concurrent_sync_trigger() {
        todo!("Implement EC-10: Concurrent sync trigger");
    }

    /// EC-11: Source hard delete under incremental mode [M3]
    /// A row deleted in PostgreSQL stays in the ClickHouse target. This is a documented limitation (FR-11), not a bug. The pipeline detail API MUST return `deletesPropagated: false` for `incremental` pipelines.
    #[tokio::test]
    async fn ec_11_source_hard_delete_under_incremental_mode() {
        todo!("Implement EC-11: Source hard delete under incremental mode");
    }

    /// EC-14: Non-Atomic ClickHouse database [M3]
    /// Creating a `full_snapshot` pipeline into a database whose engine is not `Atomic` MUST fail with `400` (`VALIDATION_ERROR`) explaining that `EXCHANGE TABLES` is unavailable.
    #[tokio::test]
    async fn ec_14_non_atomic_clickhouse_database() {
        todo!("Implement EC-14: Non-Atomic ClickHouse database");
    }

}

// ============================================================================
// Milestone M4 — BI Authoring & VCS (FR-14..FR-18)
// ============================================================================
#[cfg(test)]
mod m4_stubs {
    /// AC-10: Dataset, Metric, Chart & Published Dashboard Isolation (FR-14, FR-15) [M4]
    /// - **Given** an `editor` creates a virtual Dataset, Metric (`SUM(amount)`), ECharts bar Chart, attaches it to Dashboard `Sales`, commits `C1`, and calls `POST /api/v1/dashboards/{id}/publish`
    /// - **When** a `viewer` opens Dashboard `Sales`
    /// - **Then** the chart renders real aggregated data from commit `C1`.
    /// - **When** the `editor` saves a draft commit `C2` renaming `Sales` to `"Sales WIP"` without calling publish
    /// - **Then** the `viewer` continues seeing `"Sales"` from `C1` while the `editor` sees `"Sales WIP"` from `C2`.
    #[tokio::test]
    async fn ac_10_dataset_metric_chart_published_dashboard_isolation() {
        todo!("Implement AC-10 (FR-14, FR-15)");
    }

    /// AC-11: Draft Undo/Redo Stack in Editor (FR-16) [M4]
    /// - **Given** an `editor` opens a Dashboard draft containing 2 charts
    /// - **When** they move Chart A, resize Chart B, delete Chart B, and press `Ctrl+Z` twice
    /// - **Then** Chart B is restored to its pre-resize geometry; pressing `Ctrl+Y` once re-applies the resize without triggering a server commit until Save/Commit is clicked.
    #[tokio::test]
    async fn ac_11_draft_undo_redo_stack_in_editor() {
        todo!("Implement AC-11 (FR-16)");
    }

    /// AC-12: Immutable Commit, Structural Diff, Blame & Partial Rollback (FR-17, FR-18) [M4]
    /// - **Given** commit `C1` created by Alice contains Dashboard `Sales` (`"Sales v1"`) and Metric `GMV` (`SUM(price)`)
    /// - **When** Bob edits Dashboard title to `"Sales v2"` and Metric `GMV` to `SUM(net_price)` and saves commit `C2` with message `"Switch GMV to net price"`
    /// - **Then** `GET /api/v1/commits/diff?from=C1&to=C2` returns exact JSON pointer diffs for both assets (array elements addressed by stable ID, e.g. `/layout/<chartId>/w`); `GET /api/v1/blame?assetType=metric&assetId=<id>` attributes `expression` to Bob at `C2`; and `POST /api/v1/commits/C1/rollback` with `{"assetTargets":[{"assetType":"metric","assetId":"<gmvId>"}]}` creates a **new** commit `C3` restoring `SUM(price)` while leaving Dashboard `Sales` at `"Sales v2"` and keeping `C1` and `C2` immutable.
    #[tokio::test]
    async fn ac_12_immutable_commit_structural_diff_blame_partial_rollback() {
        todo!("Implement AC-12 (FR-17, FR-18)");
    }

    /// AC-15: Dashboard-Pinned Publishing & Disjoint Concurrent Commits (FR-15, FR-17) [M4]
    /// - **Given** Dashboards `Sales` and `Ops` both reference Metric `GMV` (`SUM(price)`), and both are published at commit `C1`
    /// - **When** an `editor` changes `GMV` to `SUM(net_price)` in commit `C2` and publishes only `Sales`
    /// - **Then** viewers of `Sales` get data computed with `SUM(net_price)`, while viewers of `Ops` still get `SUM(price)` from `C1`.
    /// - **Given** Alice and Bob both start editing from HEAD `C2`, Alice edits Chart `A` and Bob edits Chart `B`
    /// - **When** Alice commits `C3`, then Bob commits with `parentCommitId: C2`
    /// - **Then** Bob's commit is accepted as `C4` (parent `C3`) because the assets are disjoint. If Bob had also edited Chart `A`, he would receive `409 HEAD_MOVED` listing Chart `A`'s ID.
    /// 
    #[tokio::test]
    async fn ac_15_dashboard_pinned_publishing_disjoint_concurrent_commits() {
        todo!("Implement AC-15 (FR-15, FR-17)");
    }

    /// EC-3: Concurrent commits on `main` [M4]
    /// SQLite serializes commit writes (`BEGIN IMMEDIATE`). If two editors' mutations touch the same asset and the second caller's `baseBlobHash` no longer matches HEAD, the second caller MUST receive HTTP `409 Conflict` with `code: "HEAD_MOVED"`, the current `headCommitId`, and the conflicting asset IDs. Disjoint edits fast-forward (FR-17).
    #[tokio::test]
    async fn ec_03_concurrent_commits_on_main() {
        todo!("Implement EC-3: Concurrent commits on `main`");
    }

    /// EC-7: Asset deletion or partial rollback breaking references [M4]
    /// Deleting a Dataset referenced by a live Chart/Metric, or rolling back an asset to a snapshot that removes a referenced column/child asset, MUST return HTTP `409 Conflict` listing blocking dependent IDs unless bundled atomically in the same commit.
    #[tokio::test]
    async fn ec_07_asset_deletion_or_partial_rollback_breaking_references() {
        todo!("Implement EC-7: Asset deletion or partial rollback breaking references");
    }

}
