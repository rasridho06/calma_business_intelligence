-- Calma Spec 02 — Milestone M1 `dbt` projects, artifacts, runs & data contracts schema (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md
-- ("Data Models": `dbt_projects`, `dbt_runs`, `dbt_nodes`, `dbt_node_columns`,
-- `dbt_run_node_results`, `contract_check_runs`).

CREATE TABLE IF NOT EXISTS dbt_projects (
    id                     TEXT    NOT NULL PRIMARY KEY,
    name                   TEXT    NOT NULL UNIQUE,
    source_mode            TEXT    NOT NULL CHECK (source_mode IN ('managed_bundle', 'local_path')),
    local_path             TEXT    NULL,
    bundle_hash            TEXT    NULL,
    dbt_project_name       TEXT    NULL,
    target_connector_id    TEXT    NOT NULL REFERENCES connectors (id),
    target_schema          TEXT    NOT NULL,
    threads                INTEGER NOT NULL DEFAULT 4 CHECK (threads BETWEEN 1 AND 8),
    timeout_secs           INTEGER NOT NULL DEFAULT 600 CHECK (timeout_secs BETWEEN 1 AND 3600),
    allow_network_packages INTEGER NOT NULL DEFAULT 0,
    last_manifest_hash     TEXT    NULL,
    last_manifest_at       TEXT    NULL,
    created_by             TEXT    NOT NULL REFERENCES users (id),
    created_at             TEXT    NOT NULL,
    updated_at             TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_dbt_projects_connector
    ON dbt_projects (target_connector_id);

CREATE TABLE IF NOT EXISTS dbt_runs (
    id               TEXT    NOT NULL PRIMARY KEY,
    project_id       TEXT    NOT NULL REFERENCES dbt_projects (id) ON DELETE CASCADE,
    run_seq          INTEGER NOT NULL,
    command          TEXT    NOT NULL CHECK (command IN ('parse', 'compile', 'run', 'test', 'build', 'seed', 'artifact_import')),
    select_expr      TEXT    NULL,
    exclude_expr     TEXT    NULL,
    full_refresh     INTEGER NOT NULL DEFAULT 0,
    timeout_secs     INTEGER NOT NULL DEFAULT 600,
    status           TEXT    NOT NULL CHECK (status IN ('queued', 'running', 'success', 'failed', 'cancelled')),
    cancel_requested INTEGER NOT NULL DEFAULT 0,
    worker_id        TEXT    NULL,
    heartbeat_at     TEXT    NULL,
    models_succeeded INTEGER NOT NULL DEFAULT 0,
    models_failed    INTEGER NOT NULL DEFAULT 0,
    tests_passed     INTEGER NOT NULL DEFAULT 0,
    tests_failed     INTEGER NOT NULL DEFAULT 0,
    log_tail         TEXT    NOT NULL DEFAULT '',
    error_summary    TEXT    NULL,
    triggered_by     TEXT    NOT NULL REFERENCES users (id),
    started_at       TEXT    NULL,
    finished_at      TEXT    NULL,
    created_at       TEXT    NOT NULL,
    UNIQUE (project_id, run_seq)
);

CREATE UNIQUE INDEX IF NOT EXISTS idx_dbt_runs_one_active
    ON dbt_runs (project_id)
    WHERE status IN ('queued', 'running');

CREATE INDEX IF NOT EXISTS idx_dbt_runs_queue
    ON dbt_runs (status, created_at);

CREATE TABLE IF NOT EXISTS dbt_nodes (
    project_id        TEXT    NOT NULL REFERENCES dbt_projects (id) ON DELETE CASCADE,
    unique_id         TEXT    NOT NULL,
    resource_type     TEXT    NOT NULL CHECK (resource_type IN ('model', 'source', 'seed', 'snapshot', 'test')),
    package_name      TEXT    NOT NULL,
    name              TEXT    NOT NULL,
    database_name     TEXT    NULL,
    schema_name       TEXT    NOT NULL,
    relation_name     TEXT    NOT NULL,
    materialization   TEXT    NULL,
    description       TEXT    NULL,
    tags_json         TEXT    NOT NULL DEFAULT '[]',
    contract_enforced INTEGER NOT NULL DEFAULT 0,
    raw_sql           TEXT    NULL,
    compiled_sql      TEXT    NULL,
    depends_on_json   TEXT    NOT NULL DEFAULT '[]',
    updated_at        TEXT    NOT NULL,
    PRIMARY KEY (project_id, unique_id)
);

CREATE INDEX IF NOT EXISTS idx_dbt_nodes_relation
    ON dbt_nodes (project_id, schema_name, relation_name);

CREATE TABLE IF NOT EXISTS dbt_node_columns (
    project_id           TEXT    NOT NULL,
    unique_id            TEXT    NOT NULL,
    column_name          TEXT    NOT NULL,
    ordinal              INTEGER NOT NULL,
    data_type            TEXT    NULL,
    description          TEXT    NULL,
    not_null             INTEGER NOT NULL DEFAULT 0,
    is_unique            INTEGER NOT NULL DEFAULT 0,
    accepted_values_json TEXT    NULL,
    PRIMARY KEY (project_id, unique_id, column_name),
    FOREIGN KEY (project_id, unique_id) REFERENCES dbt_nodes (project_id, unique_id) ON DELETE CASCADE
);

CREATE TABLE IF NOT EXISTS dbt_run_node_results (
    run_id            TEXT    NOT NULL REFERENCES dbt_runs (id) ON DELETE CASCADE,
    unique_id         TEXT    NOT NULL,
    resource_type     TEXT    NOT NULL,
    status            TEXT    NOT NULL,
    execution_time_ms INTEGER NOT NULL DEFAULT 0,
    rows_affected     INTEGER NULL,
    failures          INTEGER NULL,
    message           TEXT    NULL,
    PRIMARY KEY (run_id, unique_id)
);

CREATE TABLE IF NOT EXISTS contract_check_runs (
    id                TEXT    NOT NULL PRIMARY KEY,
    target_type       TEXT    NOT NULL CHECK (target_type IN ('dataset', 'dbt_model')),
    target_id         TEXT    NOT NULL,
    commit_id         TEXT    NULL REFERENCES workspace_commits (id),
    dbt_run_id        TEXT    NULL REFERENCES dbt_runs (id) ON DELETE SET NULL,
    passed            INTEGER NOT NULL,
    row_count_checked INTEGER NOT NULL DEFAULT 0,
    violations_json   TEXT    NOT NULL,
    elapsed_ms        INTEGER NOT NULL,
    checked_by        TEXT    NOT NULL REFERENCES users (id),
    checked_at        TEXT    NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_contract_check_runs_target
    ON contract_check_runs (target_type, target_id, checked_at DESC);
