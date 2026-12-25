-- Calma Spec 01B — process tracking (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-24-calma-spec-01b-process-tracking.md
--
-- This file only adds columns, indexes, and values for the new columns
-- (`NFR-1`). Rebuilding a parent table would cascade into its runs, because
-- foreign keys cannot be switched off inside the migration transaction.

ALTER TABLE sync_pipelines ADD COLUMN description TEXT NOT NULL DEFAULT '';
ALTER TABLE sync_pipelines ADD COLUMN owner_id TEXT NULL REFERENCES users (id);
ALTER TABLE sync_pipelines ADD COLUMN deleted_at TEXT NULL;
ALTER TABLE sync_pipelines ADD COLUMN deleted_name TEXT NULL;
UPDATE sync_pipelines SET owner_id = created_by;

ALTER TABLE dbt_projects ADD COLUMN description TEXT NOT NULL DEFAULT '';
ALTER TABLE dbt_projects ADD COLUMN owner_id TEXT NULL REFERENCES users (id);
ALTER TABLE dbt_projects ADD COLUMN deleted_at TEXT NULL;
ALTER TABLE dbt_projects ADD COLUMN deleted_name TEXT NULL;
UPDATE dbt_projects SET owner_id = created_by;

ALTER TABLE connectors ADD COLUMN deleted_at TEXT NULL;
ALTER TABLE connectors ADD COLUMN deleted_name TEXT NULL;

ALTER TABLE sync_runs ADD COLUMN definition_json TEXT NULL;
ALTER TABLE sync_runs ADD COLUMN added_columns_json TEXT NOT NULL DEFAULT '[]';
ALTER TABLE dbt_runs ADD COLUMN definition_json TEXT NULL;

CREATE INDEX idx_audit_events_target ON audit_events (target_type, target_id, created_at);
CREATE INDEX idx_sync_runs_created ON sync_runs (created_at, id);
CREATE INDEX idx_dbt_runs_created ON dbt_runs (created_at, id);
