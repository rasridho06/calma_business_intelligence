-- Calma Spec 01 — Milestone M3 sync engine schema (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md
-- ("Data Models": `sync_pipelines`, `sync_runs`), FR-11, FR-12, FR-13, FR-19, EC-10.

CREATE TABLE IF NOT EXISTS sync_pipelines (
    id                          TEXT    NOT NULL PRIMARY KEY,
    name                        TEXT    NOT NULL UNIQUE,
    source_connector_id         TEXT    NOT NULL REFERENCES connectors (id),
    source_schema               TEXT    NOT NULL,
    source_table                TEXT    NOT NULL,
    target_connector_id         TEXT    NOT NULL REFERENCES connectors (id),
    target_database             TEXT    NOT NULL,
    target_table                TEXT    NOT NULL,
    primary_key_json            TEXT    NOT NULL,
    mode                        TEXT    NOT NULL CHECK (mode IN ('full_snapshot', 'incremental')),
    cursor_column               TEXT    NULL,
    cursor_type                 TEXT    NULL CHECK (cursor_type IN ('timestamp', 'int64', 'text')),
    last_cursor_value           TEXT    NULL,
    schema_policy               TEXT    NOT NULL CHECK (schema_policy IN ('auto_add_nullable', 'pause_and_warn')),
    target_schema_snapshot_json TEXT    NULL,
    batch_size                  INTEGER NOT NULL DEFAULT 10000,
    cursor_lookback_seconds     INTEGER NOT NULL DEFAULT 0,
    cursor_safety_lag_seconds   INTEGER NOT NULL DEFAULT 0,
    exclude_columns_json        TEXT    NOT NULL DEFAULT '[]',
    created_by                  TEXT    NOT NULL REFERENCES users (id),
    created_at                  TEXT    NOT NULL,
    updated_at                  TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_sync_pipelines_connectors
    ON sync_pipelines (source_connector_id, target_connector_id);

CREATE TABLE IF NOT EXISTS sync_runs (
    id                       TEXT    NOT NULL PRIMARY KEY,
    pipeline_id              TEXT    NOT NULL REFERENCES sync_pipelines (id) ON DELETE CASCADE,
    run_seq                  INTEGER NOT NULL,
    status                   TEXT    NOT NULL CHECK (status IN ('queued', 'running', 'success', 'failed', 'paused_schema_drift')),
    rows_read                INTEGER NOT NULL DEFAULT 0,
    rows_written             INTEGER NOT NULL DEFAULT 0,
    bytes_written            INTEGER NOT NULL DEFAULT 0,
    rows_skipped_null_cursor INTEGER NOT NULL DEFAULT 0,
    worker_id                TEXT    NULL,
    heartbeat_at             TEXT    NULL,
    cursor_before            TEXT    NULL,
    cursor_after             TEXT    NULL,
    error_summary            TEXT    NULL,
    triggered_by             TEXT    NOT NULL REFERENCES users (id),
    started_at               TEXT    NULL,
    finished_at              TEXT    NULL,
    created_at               TEXT    NOT NULL,
    UNIQUE (pipeline_id, run_seq)
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_sync_runs_one_active
    ON sync_runs (pipeline_id)
    WHERE status IN ('queued', 'running');

CREATE INDEX IF NOT EXISTS idx_sync_runs_queue
    ON sync_runs (status, created_at);
