-- Calma Spec 04 QC-2 — query history and saved queries (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-27-calma-spec-04-query-console.md
--
-- This file only adds tables and indexes.

CREATE TABLE query_history (
    id           TEXT    NOT NULL PRIMARY KEY,
    user_id      TEXT    NOT NULL REFERENCES users (id),
    connector_id TEXT    NULL REFERENCES connectors (id) ON DELETE SET NULL,
    sql          TEXT    NOT NULL,
    status       TEXT    NOT NULL CHECK (status IN ('success', 'failed', 'rejected', 'abandoned')),
    error_code   TEXT    NULL,
    elapsed_ms   INTEGER NOT NULL,
    row_count    INTEGER NULL,
    truncated    INTEGER NOT NULL DEFAULT 0 CHECK (truncated IN (0, 1)),
    started_at   TEXT    NOT NULL
);

CREATE INDEX idx_query_history_user_started ON query_history (user_id, started_at, id);
CREATE INDEX idx_query_history_started ON query_history (started_at, id);

CREATE TABLE saved_queries (
    id           TEXT    NOT NULL PRIMARY KEY,
    name         TEXT    NOT NULL UNIQUE,
    description  TEXT    NOT NULL DEFAULT '',
    connector_id TEXT    NULL REFERENCES connectors (id) ON DELETE SET NULL,
    sql          TEXT    NOT NULL,
    owner_id     TEXT    NOT NULL REFERENCES users (id),
    version      INTEGER NOT NULL DEFAULT 1,
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL
);
