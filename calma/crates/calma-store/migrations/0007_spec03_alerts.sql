-- Calma Spec 03 M2 — alert destinations and deliveries (SQLite / WAL).
--
-- Source of truth: docs/superpowers/specs/2026-12-24-calma-spec-03-scheduling-alerts.md
--
-- This file only adds tables and indexes (`NFR-6`).

CREATE TABLE alert_destinations (
    id                TEXT    NOT NULL PRIMARY KEY,
    name              TEXT    NOT NULL UNIQUE,
    type              TEXT    NOT NULL CHECK (type IN ('webhook', 'slack')),
    url_ciphertext    BLOB    NOT NULL,
    url_nonce         BLOB    NOT NULL,
    secret_ciphertext BLOB    NULL,
    secret_nonce      BLOB    NULL,
    url_host          TEXT    NOT NULL,
    enabled           INTEGER NOT NULL DEFAULT 1,
    created_at        TEXT    NOT NULL,
    updated_at        TEXT    NOT NULL
);

CREATE TABLE alert_deliveries (
    id              TEXT    NOT NULL PRIMARY KEY,
    fire_id         TEXT    NOT NULL REFERENCES schedule_fires (id) ON DELETE CASCADE,
    destination_id  TEXT    NOT NULL REFERENCES alert_destinations (id) ON DELETE CASCADE,
    event           TEXT    NOT NULL CHECK (event IN ('failed', 'still_failing', 'recovered', 'late')),
    payload_json    TEXT    NOT NULL,
    status          TEXT    NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'sent', 'failed')),
    attempts        INTEGER NOT NULL DEFAULT 0,
    next_attempt_at TEXT    NOT NULL,
    last_error      TEXT    NULL,
    created_at      TEXT    NOT NULL,
    finished_at     TEXT    NULL,
    UNIQUE (fire_id, destination_id, event)
);

CREATE INDEX idx_alert_deliveries_due ON alert_deliveries (next_attempt_at) WHERE status = 'pending';
CREATE INDEX idx_alert_deliveries_finished ON alert_deliveries (finished_at) WHERE finished_at IS NOT NULL;
CREATE INDEX idx_alert_deliveries_created ON alert_deliveries (created_at, id);
CREATE INDEX idx_alert_deliveries_destination ON alert_deliveries (destination_id, event, created_at);
