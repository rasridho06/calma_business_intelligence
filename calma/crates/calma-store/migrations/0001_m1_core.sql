-- Calma Spec 01 — Milestone M1 core schema (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md
-- ("Data Models"), FR-2 (SQLite WAL store) and EC-8 (pragma configuration).
--
-- Notes on fidelity to the spec:
--  * `connectors.type` keeps the spec column name verbatim (`type`); the Rust
--    model exposes it as `connector_type` because `type` is a Rust keyword.
--  * `dashboards` is created with the M1 subset of the spec's
--    `datasets`/`metrics`/`charts`/`dashboards` materialization
--    (`id`, `name`, `published_commit_id` NULL, `updated_at`). The spec's
--    `definition_json` / `blob_hash` / `head_commit_id` / `updated_by` columns
--    reference `asset_blobs`, `workspace_commits` and the HEAD-tree
--    materialization, which are M3/M4 tables and do not exist in M1. Creating a
--    foreign key to a table that does not exist yet would make every insert
--    fail with `no such table`, so those columns are introduced by the later
--    milestone migration that creates the referenced tables.

CREATE TABLE IF NOT EXISTS users (
    id            TEXT    NOT NULL PRIMARY KEY,
    email         TEXT    NOT NULL UNIQUE,
    name          TEXT    NOT NULL,
    password_hash TEXT    NOT NULL,
    role          TEXT    NOT NULL CHECK (role IN ('admin', 'editor', 'viewer')),
    disabled      INTEGER NOT NULL DEFAULT 0,
    created_at    TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS sessions (
    id         TEXT NOT NULL PRIMARY KEY,
    user_id    TEXT NOT NULL REFERENCES users (id) ON DELETE CASCADE,
    expires_at TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_sessions_user_id ON sessions (user_id);

CREATE TABLE IF NOT EXISTS audit_events (
    id           TEXT NOT NULL PRIMARY KEY,
    actor_id     TEXT NULL REFERENCES users (id),
    action       TEXT NOT NULL,
    target_type  TEXT NOT NULL,
    target_id    TEXT NULL,
    details_json TEXT NULL,
    created_at   TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_audit_events_created_at ON audit_events (created_at);

CREATE TABLE IF NOT EXISTS connectors (
    id                  TEXT    NOT NULL PRIMARY KEY,
    name                TEXT    NOT NULL UNIQUE,
    type                TEXT    NOT NULL CHECK (type IN ('postgres', 'clickhouse', 'local_file')),
    host                TEXT    NULL,
    port                INTEGER NULL,
    database_name       TEXT    NULL,
    schema_name         TEXT    NULL,
    username            TEXT    NULL,
    password_ciphertext BLOB    NULL,
    password_nonce      BLOB    NULL,
    key_id              TEXT    NULL,
    tls                 INTEGER NOT NULL DEFAULT 0,
    status              TEXT    NOT NULL DEFAULT 'disconnected',
    last_error          TEXT    NULL,
    last_tested_at      TEXT    NULL,
    created_by          TEXT    NOT NULL REFERENCES users (id),
    created_at          TEXT    NOT NULL,
    updated_at          TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS data_source_tables (
    id           TEXT    NOT NULL PRIMARY KEY,
    connector_id TEXT    NOT NULL REFERENCES connectors (id) ON DELETE CASCADE,
    schema_name  TEXT    NOT NULL,
    name         TEXT    NOT NULL,
    table_type   TEXT    NOT NULL,
    file_path    TEXT    NULL,
    is_queryable INTEGER NOT NULL DEFAULT 1,
    row_count    INTEGER NULL,
    columns_json TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL,
    UNIQUE (connector_id, schema_name, name)
);

CREATE TABLE IF NOT EXISTS dashboards (
    id                  TEXT NOT NULL PRIMARY KEY,
    name                TEXT NOT NULL,
    published_commit_id TEXT NULL,
    updated_at          TEXT NOT NULL
);
