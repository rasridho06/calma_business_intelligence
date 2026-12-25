-- Calma Spec 03 — schedules (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-24-calma-spec-03-scheduling-alerts.md
--
-- This file only adds tables, indexes, and nullable columns (`NFR-6`).

CREATE TABLE schedules (
    id                 TEXT    NOT NULL PRIMARY KEY,
    name               TEXT    NOT NULL UNIQUE,
    description        TEXT    NOT NULL DEFAULT '',
    cron               TEXT    NOT NULL,
    timezone           TEXT    NOT NULL,
    dbt_project_id     TEXT    NULL REFERENCES dbt_projects (id),
    dbt_command        TEXT    NULL CHECK (dbt_command IN ('run', 'test', 'build')),
    dbt_select         TEXT    NULL,
    dbt_exclude        TEXT    NULL,
    -- The two alert settings have no effect before milestone M2.
    alerts_enabled     INTEGER NOT NULL DEFAULT 1,
    late_after_minutes INTEGER NULL CHECK (late_after_minutes BETWEEN 1 AND 1440),
    paused             INTEGER NOT NULL DEFAULT 0,
    next_fire_at       TEXT    NULL,
    owner_id           TEXT    NOT NULL REFERENCES users (id),
    created_at         TEXT    NOT NULL,
    updated_at         TEXT    NOT NULL,
    deleted_at         TEXT    NULL,
    deleted_name       TEXT    NULL
);

CREATE TABLE schedule_syncs (
    schedule_id TEXT NOT NULL REFERENCES schedules (id),
    pipeline_id TEXT NOT NULL REFERENCES sync_pipelines (id),
    PRIMARY KEY (schedule_id, pipeline_id)
);

CREATE TABLE schedule_fires (
    id            TEXT NOT NULL PRIMARY KEY,
    schedule_id   TEXT NOT NULL REFERENCES schedules (id),
    scheduled_for TEXT NOT NULL,
    trigger_kind  TEXT NOT NULL CHECK (trigger_kind IN ('cron', 'manual')),
    triggered_by  TEXT NOT NULL REFERENCES users (id),
    status        TEXT NOT NULL CHECK (status IN ('open', 'success', 'failed', 'cancelled', 'missed', 'skipped_overlap')),
    error_code    TEXT NULL,
    targets_json  TEXT NOT NULL,
    created_at    TEXT NOT NULL,
    finished_at   TEXT NULL,
    UNIQUE (schedule_id, scheduled_for)
);

CREATE UNIQUE INDEX idx_schedule_fires_one_open ON schedule_fires (schedule_id) WHERE status = 'open';
CREATE INDEX idx_schedule_fires_schedule ON schedule_fires (schedule_id, created_at, id);
CREATE INDEX idx_schedule_fires_created ON schedule_fires (created_at, id);

ALTER TABLE sync_runs ADD COLUMN schedule_fire_id TEXT NULL REFERENCES schedule_fires (id);
ALTER TABLE sync_runs ADD COLUMN schedule_attempt INTEGER NULL;
ALTER TABLE sync_runs ADD COLUMN error_class TEXT NULL;
ALTER TABLE dbt_runs ADD COLUMN schedule_fire_id TEXT NULL REFERENCES schedule_fires (id);
ALTER TABLE dbt_runs ADD COLUMN schedule_attempt INTEGER NULL;

CREATE UNIQUE INDEX idx_sync_runs_fire
    ON sync_runs (schedule_fire_id, pipeline_id, schedule_attempt) WHERE schedule_fire_id IS NOT NULL;
CREATE UNIQUE INDEX idx_dbt_runs_fire
    ON dbt_runs (schedule_fire_id, project_id, schedule_attempt) WHERE schedule_fire_id IS NOT NULL;
