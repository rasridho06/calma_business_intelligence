# Calma Spec 03 — Scheduling & Failure Alerts

- **Author:** rasridho06 (with Claude)
- **Date:** 2026-12-24
- **Status:** Draft (implementation MUST NOT start before the owner approves)
- **Reviewers:** rasridho06 (pending)
- **Companion Roadmap:** `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md` (this spec narrows its Spec 03 row, see Owner Decisions)
- **Depends on:** `docs/superpowers/specs/2026-12-24-calma-spec-01b-process-tracking.md` (change history, run definitions, deletion that keeps the record)
- **Evidence:** `docs/research/reports/Calma product direction 2027.md` and its notes (`data_engineer_needs.md`, `feature_design.md`, `technical_risks.md`)

---

## Context

Calma can run a sync (today only PostgreSQL to ClickHouse) and a `dbt` project, but only when someone presses a button or calls the API. Spec 02 deferred scheduling to this spec. In the 2026-12-24 research, basic scheduling had the strongest demand evidence for teams of 1–10 people, followed by failure alerts: in an independent survey, 23% of companies with fewer than 50 people had no orchestration (n=174). The same data did not show that scheduling reduces firefighting, so this spec makes no such claim.

The execution side already exists. `sync_runs` and `dbt_runs` are SQLite queues with leases, and a partial unique index allows one active run per pipeline and per project. The scheduler therefore only decides **when** to add a run to a queue, and then watches the result. It does not need its own execution engine.

The original roadmap describes Spec 03 as a full asset-aware DAG orchestrator with backfill and live logs. This spec delivers the smallest useful part: a schedule runs a set of syncs and then at most one `dbt` command. A sync resumes from its saved cursor, so replaying every missed run would repeat work; only the newest missed time is run.

A time-zone test run on 2026-12-24 with `croner` 5.1.2 and `jiff` 1.1.1 produced the values used in `AC-2`. The `cron` crate skipped or doubled daily jobs in the same situations, and `chrono-tz` no longer receives time-zone rule updates.

### Delivery Milestones

| Milestone | Scope | FRs | Exit Gate (ACs) |
|---|---|---|---|
| **M1 — Schedules** | Schedule API, cron and time zones, firing, sync → dbt order, retries, history | FR-1 to FR-12 | AC-1 to AC-9, AC-15 |
| **M2 — Alerts** | Webhook and Slack destinations, delivery with retries, SSRF protection | FR-13 to FR-17 | AC-10 to AC-13 |
| **M3 — UI** | Schedules and Alerts screens, E2E | FR-18 | AC-14 |

### Owner Decisions

Approval of this spec also approves these choices:

| # | Decision | Alternative |
|---|---|---|
| D1 | Two fixed stages (syncs, then one `dbt` command) instead of the general DAG in the roadmap | A DAG, when users need a third stage or partial reruns |
| D2 | After downtime, run the newest missed time if it is at most 24 hours old | Skip missed runs, which avoids a nightly job starting in office hours |
| D3 | Alerts go to a webhook or Slack; email is deferred | Email first, which needs SMTP settings and a mail library |
| D4 | A scheduled run belongs to the user who owns the schedule | A system account, which needs a change to both run tables |
| D5 | Schedules and their fires are part of the permanent record (Spec 01B) | Delete fires after 90 days |

---

## Functional Requirements

### Schedules
- FR-1: `admin` and `editor` MUST be able to create, list, inspect, update, pause, resume, and delete schedules. A schedule MUST have a unique name, an owner, an optional description, a cron expression, an IANA time zone, and at least one target: 0–50 sync pipelines and an optional `dbt` target (project, command `run`, `test`, or `build`, and optional selectors validated as in Spec 02 `FR-5`). All changes MUST be recorded as Spec 01B `FR-3` to `FR-6` require, and MUST appear in its Activity screen. Deleting a schedule MUST keep its fires, as Spec 01B `FR-7` does for runs.
- FR-2: The cron expression MUST have exactly five fields. Six or seven fields, nicknames such as `@daily`, expressions with no future occurrence, and unknown time zones MUST be rejected with HTTP `400` (`VALIDATION_ERROR`). `POST /api/v1/schedules/preview` MUST return the next five occurrences without saving anything.
- FR-3: Occurrences MUST be calculated in the schedule's time zone with `croner` on `jiff`, using a time-zone database embedded in the binary. Times MUST be stored in UTC.
- FR-4: A sync pipeline or `dbt` project used by a schedule or by its open fire MUST NOT be deletable. The delete request MUST return HTTP `409` (`CONFLICT`) with the IDs of the blocking schedules.

### Firing
- FR-5: A scheduler loop MUST run in the `worker` and `all` roles only, at least every 5 seconds. When a schedule is due it MUST insert one `schedule_fires` row, unique on `(schedule_id, scheduled_for)`, and advance `next_fire_at` in the same transaction. This MUST hold with several worker processes on one database file.
- FR-6: When several occurrences were missed, only the newest MUST fire, and only if it is at most 24 hours old. If it is older, one fire with status `missed` MUST be recorded. If a fire of the same schedule is still open, the new fire MUST be recorded as `skipped_overlap` and MUST NOT start runs.
- FR-7: A paused schedule MUST NOT fire; an open fire MUST be allowed to finish. Resuming, or changing the cron expression or time zone, MUST calculate `next_fire_at` from the current time without catching up. `POST /api/v1/schedules/{id}/run` MUST start a fire immediately, also when paused, without changing `next_fire_at`; if a fire is open it MUST return HTTP `409` (`CONFLICT`).
- FR-8: Runs MUST be added through the existing sync and `dbt` queues with `triggered_by` set to the schedule owner. If the owner is disabled or no longer has the `admin` or `editor` role, the fire MUST fail with `OWNER_NOT_ALLOWED` and start no runs. An `admin` MUST be able to change the owner.

### Execution and Retries
- FR-9: The `dbt` run MUST start once, after every sync of the fire succeeded. If any sync ends in final failure or `paused_schema_drift`, the `dbt` run MUST NOT start and the fire MUST end as `failed`. Other syncs of the fire MUST still run. A schedule without syncs MUST start `dbt` directly.
- FR-10: The scheduler MUST derive progress from `sync_runs` and `dbt_runs` on each loop, so a restart at any point continues the open fire. Each run MUST carry `schedule_fire_id` and `schedule_attempt`, unique together with the pipeline or project, so that no attempt is added twice.
- FR-11: A failed sync MUST be retried only when its error class is `connection` (at most 2 retries, after 60 and 300 seconds) or `worker_lost` (at most 1 retry, after 60 seconds). A `dbt` run MUST be retried only for `worker_lost`, once. Authentication, validation, schema drift, upstream, and `dbt` model or test failures MUST NOT be retried. A user's cancellation MUST end the fire as `cancelled` without a retry.
- FR-12: If a pipeline or project already has an active run that the fire did not start, or a `dbt` bundle upload is in progress, the scheduler MUST wait and try again on the next loop. A run that cannot be added within 24 hours of `scheduled_for` MUST fail the fire with `TARGET_BUSY`. An upload MUST NOT swap files while a scheduled run is being added, also when API and worker are separate processes.

### Alerts
- FR-13: `admin` MUST be able to manage up to 10 alert destinations of type `webhook` or `slack`. URLs and signing secrets MUST be encrypted with the existing `SecretCipher` and MUST NOT be returned by the API. `POST /api/v1/alert-destinations/{id}/test` MUST send a test message.
- FR-14: Calma MUST create alerts for a schedule with `alertsEnabled` (default `true`) when: a fire ends as `failed` and the previous finished fire did not, or there is none (`failed`); fires keep failing and 24 hours passed since the last alert (`still_failing`); a fire succeeds after a failure (`recovered`); or a fire is open longer than the optional `lateAfterMinutes` (`late`, once per fire). Statuses `missed`, `skipped_overlap`, and `cancelled` MUST NOT create alerts or count as finished.
- FR-15: Alert rows MUST be created in the same transaction as the status change that causes them, one per enabled destination, unique on fire, event, and destination.
- FR-16: Delivery MUST use a 15-second timeout and at most 6 attempts, after 0 s, 5 s, 5 min, 30 min, 2 h, and 5 h. HTTP 2xx is success; every other status, including redirects, is a failure. `Retry-After` MUST be respected up to 1 hour. Webhooks MUST be signed as defined by Standard Webhooks (`webhook-id`, `webhook-timestamp`, `webhook-signature`, HMAC-SHA256), with the same ID on every attempt.
- FR-17: Before each attempt, Calma MUST resolve the destination host, reject it if any address is private, loopback, link-local, multicast, or unspecified (IPv4, IPv6, and IPv4-mapped IPv6), connect only to the checked addresses, and never follow redirects. `CALMA_ALERT_HOST_ALLOWLIST` MAY permit named hosts or networks. Destinations MUST use HTTPS unless their host is on that list. Response bodies MUST NOT be stored or shown.

### UI
- FR-18: The SPA MUST provide a Schedules screen (create, edit, pause, resume, run now, next five occurrences in the schedule's time zone and in UTC, and fire history with linked runs and errors) and, for `admin`, an Alerts screen (destinations, test, and recent deliveries).

---

## Non-Functional Requirements

- NFR-1: **Punctuality:** With an idle queue, a run MUST be added within 10 seconds of its scheduled time.
- NFR-2: **Low idle cost:** One loop over 200 schedules with none due MUST take `< 50 ms` p95 on local storage. Each result MUST be recorded with its date and commit.
- NFR-3: **Secrecy:** Destination URLs, signing secrets, connector passwords, SQL, and row data MUST NOT appear in alerts, logs, API responses, or `last_error`. Error text MUST pass through `sanitize_error_with_secret`.
- NFR-4: **Testable time:** The loop MUST take the current time as a parameter, so tests do not wait for real time.
- NFR-5: **Retention:** Fires MUST be kept, because they explain why a run started. Alert deliveries MUST be deleted 90 days after they were sent or failed.
- NFR-6: **Upgrade safety:** The migration MUST be a new numbered file that only adds tables and nullable columns. Existing runs MUST stay readable, and manual runs MUST behave as before.
- NFR-7: **Dependencies:** New crates are limited to `croner` (exact version, without its `chrono` feature), `jiff`, and `hmac`. `cargo audit` MUST show no new warning. HTTP uses the existing `reqwest`.
- NFR-8: **Real systems:** `AC-3` MUST run in CI against real PostgreSQL, ClickHouse, and `dbt`. No component may be simulated in it.

---

## Acceptance Criteria

### AC-1: Schedule Validation (FR-1, FR-2)
- **Given** an `editor`
- **When** they create schedules with `* * * * * *`, `@daily`, `61 * * * *`, `0 0 30 2 *`, time zone `Mars/Base`, or no target
- **Then** each returns HTTP `400` with `VALIDATION_ERROR` naming the wrong field, nothing is saved, and `0 6 * * *` in `Asia/Jakarta` previews its next occurrences at `23:00Z`. A `viewer` receives HTTP `403` on every schedule route.

### AC-2: Daylight-Saving Changes (FR-3)
- **Given** the embedded time-zone database on a host without system time-zone files
- **When** occurrences are calculated across the 2027 clock changes
- **Then** they equal:

| Expression | Zone | Local date | Expected (UTC) |
|---|---|---|---|
| `30 2 * * *` | America/New_York | 2027-03-14 (hour missing) | `07:00Z`, once |
| `*/30 2 * * *` | America/New_York | 2027-03-14 (hour missing) | none |
| `30 1 * * *` | America/New_York | 2027-11-07 (hour repeated) | `05:30Z`, once |
| `0 * * * *` | America/New_York | 2027-11-07 (hour repeated) | `05:00Z`, `06:00Z`, `07:00Z` |
| `0 0 * * *` | Europe/London | 2027-03-28 and 2027-03-29 | `2027-03-28T00:00Z`, `2027-03-28T23:00Z` |

### AC-3: Real Sync Then dbt (FR-5, FR-8, FR-9, NFR-1, NFR-8)
- **Given** real PostgreSQL and ClickHouse, two sync pipelines, and a `dbt` project that reads both target tables
- **When** the schedule becomes due
- **Then** both syncs succeed, one `dbt build` starts after the second one finished, its table holds the new source rows, the fire is `success`, and all three runs have the owner as `triggeredBy`.

### AC-4: No Double Firing (FR-5, FR-10)
- **Given** two scheduler instances on the same database file and one due schedule
- **When** both loops run at the same time, 100 times with new due times
- **Then** there are exactly 100 fires and 100 first attempts per pipeline.

### AC-5: Restart at Any Point (FR-10)
- **Given** a scheduler stopped after the fire was inserted, after one of two syncs was added, and after all syncs finished but before `dbt` was added
- **When** a new instance starts in each case
- **Then** the fire finishes with exactly one successful run per target.

### AC-6: Downtime, Overlap, and Pause (FR-6, FR-7)
- **Given** an hourly schedule and a test clock
- **When** the scheduler is down for 10 hours, then a fire stays open for 2 hours, then the schedule is paused for 3 hours and resumed
- **Then** the downtime creates one fire for the newest hour, the open period creates `skipped_overlap` fires without runs, and the pause creates no fires. A yearly schedule missed by 48 hours creates one `missed` fire and no runs. "Run now" while paused starts one fire and leaves `nextFireAt` unchanged.

### AC-7: Retry Rules (FR-9, FR-11)
- **Given** one schedule per failure type
- **When** a sync fails with `connection` twice and then succeeds, one fails with `authentication`, one ends in `paused_schema_drift`, one is `worker_lost` twice, and a `dbt` test fails
- **Then** they make 3, 1, 1, 2, and 1 attempts. Only the first schedule goes on to start `dbt`, exactly once. The first retry is not added before 60 seconds.

### AC-8: Busy Targets (FR-12)
- **Given** a manual sync that is running when the fire starts, and a `dbt` bundle upload in progress in a separate API process
- **When** the scheduler loop runs
- **Then** the fire stays open without an error, its runs are added after the manual run and the upload finish, and after 24 hours of a busy target the fire fails with `TARGET_BUSY`.

### AC-9: Owners and Deletion (FR-4, FR-8, NFR-6)
- **Given** a schedule whose owner is disabled, and a pipeline used by another schedule
- **When** the first schedule is due an editor deletes the pipeline, and a third schedule with finished fires is deleted
- **Then** the fire fails with `OWNER_NOT_ALLOWED` without runs, the pipeline delete returns HTTP `409` listing the schedule ID, and the fires of the deleted schedule stay visible in Activity. A database created by the previous release migrates with all runs intact.

### AC-10: Alerts on Changes Only (FR-14, FR-15)
- **Given** an hourly schedule with one destination
- **When** its fires end as success, failed, failed, `skipped_overlap`, failed, success
- **Then** exactly two alerts exist: `failed` and `recovered`. If it fails for 25 hours, one `still_failing` alert is added. With `lateAfterMinutes: 30`, a fire open for 90 minutes creates one `late` alert.

### AC-11: Signed Delivery and Retries (FR-16)
- **Given** a test receiver on the allowlist that answers `500`, `302`, `429` with `Retry-After: 120`, then `204`
- **When** one alert is delivered with a test clock
- **Then** the receiver sees 4 attempts with the same `webhook-id`, each signature verifies against the raw body, the redirect target receives nothing, and the wait after `429` is at least 120 seconds. A receiver that never succeeds is tried 6 times and the delivery ends as `failed`.

### AC-12: Destination Protection (FR-17)
- **Given** no allowlist
- **When** destinations use `http://example.com`, `https://127.0.0.1`, `https://169.254.169.254`, `https://[::ffff:10.0.0.1]`, or a host that resolves to one public and one private address, or that changes to a private address between two attempts
- **Then** no connection is opened to any private address and the request or delivery reports "destination not allowed" without the resolved address.

### AC-13: Secrets Stay Secret (FR-13, NFR-3)
- **Given** a Slack destination and a sync that fails with an error containing the connector password
- **When** the alert is sent and the API, the SQLite file, and the logs are inspected
- **Then** none contains the Slack URL, the signing secret, or the password in plain text. An `editor` receives HTTP `403` on alert-destination routes.

### AC-14: Schedules and Alerts UI (FR-18)
- **Given** an `admin` in the SPA and a local test receiver on the allowlist
- **When** Playwright creates a schedule, sees five upcoming times, runs it now against an unreachable source, and opens its history
- **Then** the fire is shown as failed with its error and a link to the run, the delivery is listed as sent, and pausing and resuming update the next run time.

### AC-15: Idle Cost, Retention, and Dependencies (NFR-2, NFR-4, NFR-5, NFR-7)
- **Given** 200 schedules that are not due, and finished fires with alert deliveries that are 91 days, 89 days, and 1 hour old
- **When** the loop runs 100 times with a test clock
- **Then** its p95 is below 50 ms in a release build, only the 91-day-old deliveries are deleted, all fires and runs remain, and `cargo audit` shows no warning that `main` does not show.

---

## Edge Cases

- EC-1: The system clock moves back → the unique key prevents a second fire for the same time.
- EC-2: The system clock jumps forward and is corrected → on each loop, a `next_fire_at` later than the next occurrence after now is reset to that occurrence.
- EC-3: SQLite is busy → the loop logs a warning and tries again; it MUST NOT stop the worker process.
- EC-4: The `dbt` runtime is unavailable → the run fails with `DBT_RUNTIME_UNAVAILABLE`, is not retried, and creates an alert.
- EC-5: A schedule is edited while a fire is open → the open fire uses the targets it started with.
- EC-6: A schedule is deleted while a fire is open → HTTP `409`; it can be paused and then deleted when the fire ends.
- EC-7: DNS fails or the receiver is down → counts as a failed attempt; fires and runs are not affected.
- EC-8: `CALMA_MASTER_KEY` changed → delivery ends as `failed` with `SECRET_DECRYPTION_FAILED` and the Alerts screen shows it.
- EC-9: More syncs are due than one worker can handle → they wait in the queue in order. The 24-hour limit in `FR-12` applies only to adding runs, not to waiting in the queue.
- EC-10: The Calma process itself is stopped → it cannot send alerts. The README MUST recommend an external check of `GET /api/v1/health`.

---

## API Contracts

All routes are under `/api/v1`, use the existing `ApiError` envelope, and follow the existing CSRF rules. Schedule routes need `admin` or `editor`; alert routes need `admin`. Errors: `400 VALIDATION_ERROR`, `401 UNAUTHORIZED`, `403 FORBIDDEN`, `404 NOT_FOUND`, `409 CONFLICT`. `OWNER_NOT_ALLOWED` and `TARGET_BUSY` are values of `errorCode` on a fire, not HTTP error codes.

- `GET /api/v1/schedules` → `ScheduleDto[]`
- `POST /api/v1/schedules` → `201` `ScheduleDto`
- `POST /api/v1/schedules/preview` → `{ occurrences: string[] }`
- `GET /api/v1/schedules/{id}` → `ScheduleDto`
- `PATCH /api/v1/schedules/{id}` → `ScheduleDto` (pause and resume use `paused`)
- `DELETE /api/v1/schedules/{id}` → `204`
- `POST /api/v1/schedules/{id}/run` → `202` `ScheduleFireDto`
- `GET /api/v1/schedules/{id}/fires?limit=50` → `ScheduleFireDto[]`, newest first, at most 200
- `GET /api/v1/alert-destinations` → `AlertDestinationDto[]`
- `POST /api/v1/alert-destinations` → `201` `AlertDestinationDto`
- `PATCH /api/v1/alert-destinations/{id}` → `AlertDestinationDto`
- `DELETE /api/v1/alert-destinations/{id}` → `204`
- `POST /api/v1/alert-destinations/{id}/test` → `{ delivered: boolean; error: string | null }`
- `GET /api/v1/alert-deliveries?limit=50` → `AlertDeliveryDto[]`, newest first, at most 200

```typescript
interface ScheduleInput {
  name: string;
  description?: string; // at most 2,000 characters
  cron: string; // five fields
  timezone: string; // IANA name
  syncPipelineIds: string[];
  dbt: {
    projectId: string;
    command: "run" | "test" | "build";
    select?: string;
    exclude?: string;
  } | null;
  alertsEnabled?: boolean; // default true
  lateAfterMinutes?: number | null; // 1–1440
  paused?: boolean; // default false
  ownerId?: string; // PATCH by admin only
}

interface ScheduleDto extends Required<Omit<ScheduleInput, "ownerId">> {
  id: string;
  ownerId: string;
  nextFireAt: string | null; // null while paused
  lastFire: ScheduleFireDto | null;
  createdAt: string;
  updatedAt: string;
}

interface ScheduleFireDto {
  id: string;
  scheduleId: string;
  scheduledFor: string;
  trigger: "cron" | "manual";
  status: "open" | "success" | "failed" | "cancelled" | "missed" | "skipped_overlap";
  errorCode: "RUN_FAILED" | "OWNER_NOT_ALLOWED" | "TARGET_BUSY" | null;
  runs: { kind: "sync" | "dbt"; runId: string; targetId: string; attempt: number; status: string; errorSummary: string | null }[];
  createdAt: string;
  finishedAt: string | null;
}

interface AlertDestinationInput {
  name: string;
  type: "webhook" | "slack";
  url?: string; // write-only; required on create
  signingSecret?: string; // write-only; required on create for webhook, 24–64 random bytes, base64
  enabled?: boolean;
}

interface AlertDestinationDto {
  id: string;
  name: string;
  type: "webhook" | "slack";
  urlHost: string; // for slack always "hooks.slack.com"
  enabled: boolean;
}

interface AlertDeliveryDto {
  id: string;
  destinationId: string;
  fireId: string;
  event: AlertEvent;
  status: "pending" | "sent" | "failed";
  attempts: number;
  lastError: string | null;
  createdAt: string;
}

type AlertEvent = "failed" | "still_failing" | "recovered" | "late";

// Body of a generic webhook. Slack receives { text } with the same facts.
interface AlertPayload {
  type: `schedule.${AlertEvent}` | "test";
  timestamp: string;
  data: {
    scheduleId: string;
    scheduleName: string;
    fireId: string;
    scheduledFor: string;
    status: string;
    failedRuns: { kind: string; runId: string; targetName: string; error: string }[];
  };
}
```

---

## Data Models

Times are RFC 3339 UTC text, as in the existing tables.

### `schedules`

| Column | Type | Constraints |
|---|---|---|
| `id` | TEXT | Primary key |
| `name` | TEXT | Not null, unique |
| `description` | TEXT | Not null, default `''` |
| `deleted_at`, `deleted_name` | TEXT | As in Spec 01B |
| `cron` | TEXT | Not null |
| `timezone` | TEXT | Not null |
| `dbt_project_id` | TEXT | Null, references `dbt_projects`, delete restricted |
| `dbt_command`, `dbt_select`, `dbt_exclude` | TEXT | Null when there is no `dbt` target |
| `alerts_enabled` | INTEGER | Not null, default 1 |
| `late_after_minutes` | INTEGER | Null, 1–1440 |
| `paused` | INTEGER | Not null, default 0 |
| `next_fire_at` | TEXT | Null while paused; indexed |
| `owner_id` | TEXT | Not null, references `users` |
| `created_at`, `updated_at` | TEXT | Not null |

### `schedule_syncs`

| Column | Type | Constraints |
|---|---|---|
| `schedule_id` | TEXT | References `schedules`, cascade on delete |
| `pipeline_id` | TEXT | References `sync_pipelines`, delete restricted; primary key with `schedule_id` |

### `schedule_fires`

| Column | Type | Constraints |
|---|---|---|
| `id` | TEXT | Primary key |
| `schedule_id` | TEXT | Not null, references `schedules` |
| `scheduled_for` | TEXT | Not null; unique with `schedule_id` |
| `trigger_kind` | TEXT | `cron` or `manual` |
| `status` | TEXT | Values of `ScheduleFireDto.status`; at most one `open` per schedule (partial unique index) |
| `error_code` | TEXT | Null |
| `targets_json` | TEXT | Not null; targets at the start of the fire (`EC-5`) |
| `created_at`, `finished_at` | TEXT | `finished_at` is null while open |

### Added columns

| Table | Column | Constraints |
|---|---|---|
| `sync_runs`, `dbt_runs` | `schedule_fire_id` TEXT | Null, references `schedule_fires` |
| `sync_runs`, `dbt_runs` | `schedule_attempt` INTEGER | Null; unique with `schedule_fire_id` and the pipeline or project |
| `sync_runs`, `dbt_runs` | `error_class` TEXT | Null; `connection`, `authentication`, `validation`, `schema_drift`, `upstream`, `store`, `worker_lost`, or `other` |
| `dbt_projects` | `bundle_swap_started_at` TEXT | Null; set in the transaction that checks for active runs, cleared after the swap, ignored when older than 10 minutes (`FR-12`) |

### `alert_destinations`

| Column | Type | Constraints |
|---|---|---|
| `id`, `name` | TEXT | Primary key; `name` is unique |
| `type` | TEXT | `webhook` or `slack` |
| `url_ciphertext`, `url_nonce` | BLOB | Not null; encrypted like `connectors.password_ciphertext`, bound to the row ID |
| `secret_ciphertext`, `secret_nonce` | BLOB | Null for Slack |
| `url_host` | TEXT | Not null |
| `enabled` | INTEGER | Not null, default 1 |
| `created_at`, `updated_at` | TEXT | Not null |

### `alert_deliveries`

| Column | Type | Constraints |
|---|---|---|
| `id` | TEXT | Primary key; sent as `webhook-id` |
| `fire_id` | TEXT | References `schedule_fires`, cascade on delete |
| `destination_id` | TEXT | References `alert_destinations`, cascade on delete |
| `event` | TEXT | Unique with `fire_id` and `destination_id` |
| `payload_json` | TEXT | Not null; sanitised, fixed at creation so every attempt sends the same body |
| `status` | TEXT | `pending`, `sent`, or `failed` |
| `attempts`, `next_attempt_at` | INTEGER, TEXT | Used by the delivery loop |
| `last_error` | TEXT | Null; no URL, address, or response body |
| `created_at` | TEXT | Not null |

---

## Out of Scope

- OS-1: A general DAG, conditions, branching, and event triggers (D1). Two stages cover sync followed by `dbt`.
- OS-2: Backfill over a date range. Pipelines have no date window; `full_snapshot` and `dbt` full refresh exist.
- OS-3: Configurable retry counts, catch-up rules, and concurrency. Fixed values come first; add an option when a user needs it.
- OS-4: Email, Microsoft Teams, PagerDuty, and alert routing per schedule. The generic webhook can feed such tools.
- OS-5: Alerts for manual runs and for contract checks. The person who started a manual run sees its result.
- OS-6: Table freshness checks against source data. `lateAfterMinutes` covers late runs, not stale content.
- OS-7: Running several syncs in parallel, and merging the two worker implementations. Neither is needed for correct scheduling.
- OS-8: Dashboard refresh and report delivery. Dashboards query live data today.
- OS-9: High availability. SQLite WAL needs all processes on one host.
