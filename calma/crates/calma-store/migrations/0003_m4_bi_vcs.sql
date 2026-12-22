-- Calma Spec 01 — Milestone M4 BI authoring & content-addressed VCS schema (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md
-- ("Data Models": `workspace_branches`, `workspace_commits`, `asset_blobs`,
-- `commit_tree_entries`, `workspace_asset_changes`, `datasets`, `metrics`,
-- `charts`, `dashboards`), FR-6, FR-14, FR-15, FR-17, FR-18, EC-3, EC-7, NFR-2.

CREATE TABLE IF NOT EXISTS workspace_branches (
    name           TEXT NOT NULL PRIMARY KEY,
    head_commit_id TEXT NULL REFERENCES workspace_commits (id),
    updated_at     TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS workspace_commits (
    id               TEXT    NOT NULL PRIMARY KEY,
    seq              INTEGER NOT NULL,
    branch           TEXT    NOT NULL DEFAULT 'main' REFERENCES workspace_branches (name),
    parent_commit_id TEXT    NULL REFERENCES workspace_commits (id),
    author_id        TEXT    NOT NULL REFERENCES users (id),
    message          TEXT    NOT NULL,
    content_hash     TEXT    NOT NULL,
    created_at       TEXT    NOT NULL,
    UNIQUE (branch, seq)
);

CREATE INDEX IF NOT EXISTS idx_workspace_commits_branch_seq
    ON workspace_commits (branch, seq DESC);

-- Seed `main` after `workspace_commits` exists so FK checks succeed under `PRAGMA foreign_keys = ON`.
INSERT OR IGNORE INTO workspace_branches (name, head_commit_id, updated_at)
VALUES ('main', NULL, '1970-01-01T00:00:00.000Z');

CREATE TABLE IF NOT EXISTS asset_blobs (
    hash           TEXT NOT NULL PRIMARY KEY,
    asset_type     TEXT NOT NULL CHECK (asset_type IN ('dataset', 'metric', 'chart', 'dashboard')),
    canonical_json TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS commit_tree_entries (
    commit_id  TEXT NOT NULL REFERENCES workspace_commits (id),
    asset_type TEXT NOT NULL CHECK (asset_type IN ('dataset', 'metric', 'chart', 'dashboard')),
    asset_id   TEXT NOT NULL,
    blob_hash  TEXT NOT NULL REFERENCES asset_blobs (hash),
    PRIMARY KEY (commit_id, asset_type, asset_id)
);

CREATE TABLE IF NOT EXISTS workspace_asset_changes (
    id               TEXT NOT NULL PRIMARY KEY,
    commit_id        TEXT NOT NULL REFERENCES workspace_commits (id),
    asset_type       TEXT NOT NULL CHECK (asset_type IN ('dataset', 'metric', 'chart', 'dashboard')),
    asset_id         TEXT NOT NULL,
    action           TEXT NOT NULL CHECK (action IN ('create', 'update', 'delete')),
    before_blob_hash TEXT NULL REFERENCES asset_blobs (hash),
    after_blob_hash  TEXT NULL REFERENCES asset_blobs (hash)
);

CREATE INDEX IF NOT EXISTS idx_workspace_asset_changes_asset
    ON workspace_asset_changes (asset_type, asset_id, commit_id);

CREATE INDEX IF NOT EXISTS idx_workspace_asset_changes_commit
    ON workspace_asset_changes (commit_id);

CREATE TABLE IF NOT EXISTS datasets (
    id              TEXT NOT NULL PRIMARY KEY,
    name            TEXT NOT NULL,
    connector_id    TEXT NOT NULL REFERENCES connectors (id),
    definition_json TEXT NOT NULL,
    blob_hash       TEXT NOT NULL REFERENCES asset_blobs (hash),
    head_commit_id  TEXT NOT NULL REFERENCES workspace_commits (id),
    updated_by      TEXT NOT NULL REFERENCES users (id),
    updated_at      TEXT NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_datasets_connector_id
    ON datasets (connector_id);

CREATE TABLE IF NOT EXISTS metrics (
    id              TEXT NOT NULL PRIMARY KEY,
    name            TEXT NOT NULL,
    definition_json TEXT NOT NULL,
    blob_hash       TEXT NOT NULL REFERENCES asset_blobs (hash),
    head_commit_id  TEXT NOT NULL REFERENCES workspace_commits (id),
    updated_by      TEXT NOT NULL REFERENCES users (id),
    updated_at      TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS charts (
    id              TEXT NOT NULL PRIMARY KEY,
    name            TEXT NOT NULL,
    definition_json TEXT NOT NULL,
    blob_hash       TEXT NOT NULL REFERENCES asset_blobs (hash),
    head_commit_id  TEXT NOT NULL REFERENCES workspace_commits (id),
    updated_by      TEXT NOT NULL REFERENCES users (id),
    updated_at      TEXT NOT NULL
);

-- Replace the M1 `dashboards` stub with the full HEAD materialization table
-- carrying foreign keys to `asset_blobs`, `workspace_commits`, and `users`.
DROP TABLE IF EXISTS dashboards;

CREATE TABLE dashboards (
    id                  TEXT NOT NULL PRIMARY KEY,
    name                TEXT NOT NULL,
    definition_json     TEXT NOT NULL,
    blob_hash           TEXT NOT NULL REFERENCES asset_blobs (hash),
    head_commit_id      TEXT NOT NULL REFERENCES workspace_commits (id),
    published_commit_id TEXT NULL REFERENCES workspace_commits (id),
    updated_by          TEXT NOT NULL REFERENCES users (id),
    updated_at          TEXT NOT NULL
);
