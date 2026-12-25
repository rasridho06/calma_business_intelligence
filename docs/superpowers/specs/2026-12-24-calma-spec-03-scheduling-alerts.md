# Calma Spec 03 — Scheduling & Failure Alerts

- **Author:** rasridho06 (with Claude)
- **Date:** 2026-12-24
- **Status:** Approved (2026-12-25, including decisions D1–D5; `FR-14`, `FR-16`, `FR-17`, `NFR-3`, and the alert contracts refined during M2)
- **Reviewers:** rasridho06
- **Companion Roadmap:** `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md` (this spec narrows its Spec 03 row, see Owner Decisions)
- **Depends on:** `docs/superpowers/specs/2026-12-24-calma-spec-01b-process-tracking.md` (change history, run definitions, deletion that keeps the record)
- **Evidence:** `docs/research/reports/Calma product direction 2027.md` and its notes (`data_engineer_needs.md`, `feature_design.md`, `technical_risks.md`)

---

## Context

Calma can run a sync (today only PostgreSQL to ClickHouse) and a `dbt` project, but only when someone presses a button or calls the API. Spec 02 deferred scheduling to this spec. In the 2026-12-24 research, basic scheduling had the strongest demand evidence for teams of 1–10 people, followed by failure alerts: in an independent survey, 23% of companies with fewer than 50 people had no orchestration (n=174). The same data did not show that scheduling reduces firefighting, so this spec makes no such claim.

The execution side already exists. `sync_runs` and `dbt_runs` are SQLite queues with leases, and a partial unique index allows one active run per pipeline and per project. The scheduler therefore only decides **when** to add a run to a queue, and then watches the result. It does not need its own execution engine.

The original roadmap describes Spec 03 as a full asset-aware DAG orchestrator with backfill and live logs. This spec delivers the smallest useful part: a schedule runs a set of syncs and then at most one `dbt` command. A sync resumes from its saved cursor, so replaying every missed run would repeat work; only the newest missed time is run.

A time-zone test run on 2026-12-24 with `croner` 5.1.2 and `jiff` 1.1.1 produced the values used in `AC-2`. The `cron` crate skipped or doubled daily jobs in the same situations, and `chrono-tz` no longer receives time-zone rule updates.

### Review Against the Code (2026-12-25, `main` at `7221cf6`)

The first draft was written before Spec 01B was built. Reading the merged code changed these points:

| Finding | Evidence | Change |
|---|---|---|
| A normal restart ends a `dbt` run as `SERVER_SHUTDOWN`, which the draft did not retry, so an update of Calma at night would have failed the schedule | `calma-dbt/src/worker.rs`, `map_subprocess_outcome` | FR-11, AC-7 |
| A source database that restarts or has no free connections is stored as `Upstream`, not `Connection`, so it would not have been retried. Timeouts were not retried either | `calma-connector/src/postgres.rs`, `map_pg_error`; `calma-sync/src/pg_reader.rs`, `map_engine_error` | FR-11, `error_class` |
| Spec 01B hides deleted objects on every normal route, so the fires of a deleted schedule had no route to be read from | Spec 01B `FR-7`, `calma-store/src/activity.rs` | FR-19 replaces `/schedules/{id}/fires` |
| Foreign keys no longer protect a pipeline that a schedule uses, because deletion only marks the row | `calma-store/src/history.rs`, `mark_deleted` | FR-4 |
| The user of a run is only a label: a run uses the credentials of the connector | No use of `triggered_by` in the `calma-sync` and `calma-dbt` workers | D4, FR-8 |
| A "Run now" fire was recorded under the owner, not under the person who pressed the button | FR-8 of the first draft | FR-8, `triggered_by` |
| A bundle upload unpacks to a temporary folder and only renames it at the end, so the rename can happen inside the write transaction | `calma-dbt/src/bundle.rs`, `extract_dbt_bundle_with_limits` | FR-12; column `bundle_swap_started_at` removed |
| `jiff` reads the time-zone files of the system by default (19 file accesses in a test); with `tzdb-bundle-always` it read none and gave the values of `AC-2` | Test on 2026-12-25 | NFR-7 |
| The HTTP client uses the proxy settings of the system by default, which would bypass the address check | `reqwest` 0.12.28, `auto_sys_proxy: true` | FR-17 |

### Delivery Milestones

| Milestone | Scope | FRs | Exit Gate (ACs) |
|---|---|---|---|
| **M1 — Schedules** | Schedule API and screen, cron and time zones, firing, sync → dbt order, retries, history | FR-1 to FR-12, FR-18, FR-19 | AC-1 to AC-9, AC-14, AC-15 |
| **M2 — Alerts** | Webhook and Slack destinations, delivery with retries, SSRF protection, Alerts screen | FR-13 to FR-17, FR-20 | AC-10 to AC-13, AC-16, AC-17 |

Each milestone can be released on its own.

### Owner Decisions

Approval of this spec also approves these choices:

| # | Decision | Alternative |
|---|---|---|
| D1 | Two fixed stages (syncs, then one `dbt` command) instead of the general DAG in the roadmap | A DAG, when users need a third stage or partial reruns |
| D2 | After downtime, run the newest missed time if it is at most 24 hours old | Skip missed runs, which avoids a nightly job starting in office hours |
| D3 | Alerts go to a webhook or Slack; email is deferred | Email first, which needs SMTP settings and a mail library |
| D4 | A scheduled run is recorded under the owner of the schedule. If the owner is disabled, the schedule keeps running and shows the owner as "Disabled", as Spec 01B does for processes | Stop the schedule until it has a new owner. This is stricter, but nightly data stops when someone leaves |
| D5 | Schedules and their fires are part of the permanent record (Spec 01B) | Delete fires after 90 days |

---

## Functional Requirements

### Schedules
- FR-1: `admin` and `editor` MUST be able to create, list, inspect, update, pause, resume, and delete schedules. A schedule MUST have a unique name, an owner, an optional description, a cron expression, an IANA time zone, and at least one target: 0–50 sync pipelines and an optional `dbt` target (project, command `run`, `test`, or `build`, and optional selectors validated as in Spec 02 `FR-5`). All changes MUST be recorded as Spec 01B `FR-3` to `FR-6` require, and MUST appear in its Activity screen. Deleting a schedule MUST keep its fires, as Spec 01B `FR-7` does for runs. The rules for description and owner are those of Spec 01B `FR-1`.
- FR-2: The cron expression MUST have exactly five fields. Six or seven fields and nicknames such as `@daily`, which `croner` accepts, expressions with no future occurrence, and unknown time zones MUST be rejected with HTTP `400` (`VALIDATION_ERROR`). `POST /api/v1/schedules/preview` MUST return the next five occurrences without saving anything.
- FR-3: Occurrences MUST be calculated in the schedule's time zone with `croner` on `jiff`, using a time-zone database embedded in the binary. Times MUST be stored in UTC.
- FR-4: A sync pipeline or `dbt` project used by a schedule or by its open fire MUST NOT be deletable. The delete request MUST return HTTP `409` (`CONFLICT`) with the IDs of the blocking schedules. A deleted schedule MUST NOT block. The store MUST check this inside the transaction of the deletion, and creating or changing a schedule MUST check inside its own transaction that every target still exists, because foreign keys do not protect rows that are only marked as deleted.

### Firing
- FR-5: A scheduler loop MUST run in the `worker` and `all` roles only, at least every 5 seconds. When a schedule is due it MUST insert one `schedule_fires` row, unique on `(schedule_id, scheduled_for)`, and advance `next_fire_at` in the same transaction. This MUST hold with several worker processes on one database file.
- FR-6: When several occurrences were missed, only the newest MUST fire, and only if it is at most 24 hours old. If it is older, one fire with status `missed` MUST be recorded. If a fire of the same schedule is still open, the new fire MUST be recorded as `skipped_overlap` and MUST NOT start runs.
- FR-7: A paused schedule MUST NOT fire; an open fire MUST be allowed to finish. Resuming, or changing the cron expression or time zone, MUST calculate `next_fire_at` from the current time without catching up. `POST /api/v1/schedules/{id}/run` MUST start a fire immediately, also when paused, without changing `next_fire_at`; if a fire is open it MUST return HTTP `409` (`CONFLICT`).
- FR-8: Runs MUST be added through the existing sync and `dbt` queues and MUST store their definition as Spec 01B `FR-9` requires. `triggered_by` of the fire and its runs MUST be the schedule owner for a cron fire and the person who pressed the button for "Run now". A disabled owner MUST NOT stop the schedule.

### Execution and Retries
- FR-9: The `dbt` run MUST start once, after every sync of the fire succeeded. If any sync ends in final failure or `paused_schema_drift`, the `dbt` run MUST NOT start and the fire MUST end as `failed`. Other syncs of the fire MUST still run. A schedule without syncs MUST start `dbt` directly.
- FR-10: The scheduler MUST derive progress from `sync_runs` and `dbt_runs` on each loop, so a restart at any point continues the open fire. Each run MUST carry `schedule_fire_id` and `schedule_attempt`, unique together with the pipeline or project, so that no attempt is added twice.
- FR-11: A failed sync MUST be retried only when its error class is `transient` (at most 2 retries, after 60 and 300 seconds) or `worker_lost` (at most 1 retry, after 60 seconds). A `dbt` run MUST be retried once, after 60 seconds, only when its error is `WORKER_LOST` or `SERVER_SHUTDOWN`. Authentication, validation, schema drift, other upstream errors, and `dbt` model or test failures MUST NOT be retried. A user's cancellation of the `dbt` run MUST end the fire as `cancelled` without a retry.
- FR-12: If a pipeline or project already has an active run that the fire did not start, the scheduler MUST wait and try again on the next loop. A run that cannot be added within 24 hours of `scheduled_for` MUST fail the fire with `TARGET_BUSY`. A bundle upload MUST replace the project files inside the same write transaction that checks for active runs and records the upload; unpacking MUST happen before it. A run therefore sees either the old or the new files, also when API and worker are separate processes.

### Alerts
- FR-13: `admin` MUST be able to manage up to 10 alert destinations of type `webhook` or `slack`. URLs and signing secrets MUST be encrypted with the existing `SecretCipher` and MUST NOT be returned by the API. A `slack` URL MUST have the host `hooks.slack.com`. Changes MUST write an audit event with the name and host only; like events about users, they are not part of Activity. `POST /api/v1/alert-destinations/{id}/test` MUST send a test message.
- FR-14: Calma MUST create alerts for a schedule with `alertsEnabled` (default `true`) when: a fire ends as `failed` and the previous finished fire did not, or there is none (`failed`); fires keep failing and the fire is planned at least 23 hours after the last one with a `failed` or `still_failing` alert (`still_failing`); a fire succeeds after a failure (`recovered`); or a fire is open longer than the optional `lateAfterMinutes` (`late`, once per fire). Statuses `missed`, `skipped_overlap`, and `cancelled` MUST NOT create alerts or count as finished.
  The planned times count, not the ends of the runs, so a daily schedule is reported every day, also when clocks change. The 23 hours count per destination, so one that was added during a failure gets its first alert with the next failed fire. "Run now" of a schedule creates a fire and therefore alerts like any other.
- FR-15: Alert rows MUST be created in the same transaction as the status change that causes them, one per enabled destination, unique on fire, event, and destination.
- FR-16: Delivery MUST use a 15-second timeout and at most 6 attempts, after 0 s, 5 s, 5 min, 30 min, 2 h, and 5 h, each counted from the end of the attempt before it. HTTP 2xx is success; every other status, including redirects, is a failure. `Retry-After` MUST be respected up to 1 hour. Webhooks MUST be signed as defined by Standard Webhooks (`webhook-id`, `webhook-timestamp`, `webhook-signature`, HMAC-SHA256), with the same ID on every attempt.
  A new `failed`, `still_failing`, or `recovered` alert MUST end the alerts of the same schedule and destination that still wait for an attempt, so that an old failure is not reported after a recovery. A `late` alert ends only waiting `late` alerts. An attempt that is already on its way is not stopped.
- FR-17: Before each attempt, Calma MUST resolve the destination host, reject it if any address is not a public one, connect only to the checked addresses, use no proxy, and never follow redirects. Not public are private, loopback, link-local, multicast, unspecified, and reserved addresses, `100.64.0.0/10`, IPv6 unique local addresses, and IPv6 addresses that contain such an IPv4 address (IPv4-mapped and `64:ff9b::/96`). `CALMA_ALERT_HOST_ALLOWLIST` MAY permit named hosts or networks. Destinations MUST use HTTPS unless their host, as written in the URL, is on that list. Response bodies MUST NOT be stored or shown.

### UI
- FR-18: The SPA MUST provide a Schedules screen for `admin` and `editor`: create, edit, pause, resume, delete, run now, and the next five occurrences in the schedule's time zone and in UTC. Each schedule MUST link to its history in Activity.
- FR-19: `GET /api/v1/activity/fires` MUST return the fires of all schedules, newest first, including those of deleted schedules, with filters by schedule, status, and time and with the paging of Spec 01B `FR-11`. Activity MUST show them in a third view with their linked runs and errors, MUST show in the Runs view which schedule started a run, and MUST include schedules in the Changes view.
- FR-20: The SPA MUST provide an Alerts screen for `admin` with destinations, test, and recent deliveries.

---

## Non-Functional Requirements

- NFR-1: **Punctuality:** With an idle queue, a run MUST be added within 10 seconds of its scheduled time.
- NFR-2: **Low idle cost:** One loop over 200 schedules with none due MUST take `< 50 ms` p95 on local storage. Each result MUST be recorded with its date and commit.
- NFR-3: **Secrecy:** Destination URLs, signing secrets, connector passwords, SQL, and row data MUST NOT appear in alerts, logs, API responses, or `last_error`. Error text MUST pass through `sanitize_error_with_secret`. Because it can still quote SQL and row data, alerts MUST carry only a fixed description of the error and the run ID; the text stays in Activity.
- NFR-4: **Testable time:** The loop MUST take the current time as a parameter, so tests do not wait for real time.
- NFR-5: **Retention:** Fires MUST be kept, because they explain why a run started. Alert deliveries MUST be deleted 90 days after they were sent or failed.
- NFR-6: **Upgrade safety:** The migration MUST be a new numbered file that only adds tables, indexes, and nullable columns. Existing runs MUST stay readable, and manual runs MUST behave as before. The previous release cannot open an upgraded database, so the README MUST tell the user to run `calma backup` first.
- NFR-7: **Dependencies:** New crates are limited to `croner` (exact version, without its `chrono` feature), `jiff` (with `tzdb-bundle-always` and without default features), and `hmac`. `cargo audit` MUST show no new warning. HTTP uses the existing `reqwest`.
- NFR-8: **Real systems:** `AC-3` MUST run in CI against real PostgreSQL, ClickHouse, and `dbt`. No component may be simulated in it.

### Measured

2026-12-25, commit `7956a23`, release build, AMD Ryzen 5 5600U with a local NVMe disk, 200 schedules with three syncs and `dbt` that are not due, four rounds of `ac_15_idle_cost` in `calma-scheduler/tests/scheduler_tests.rs`:

| Requirement | Limit | Result (p95) |
|---|---|---|
| NFR-2, one loop, 100 loops per round | 50 ms | 2.6 to 3.1 ms; median 1.5 to 1.9 ms |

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
- **When** a sync fails with `transient` twice and then succeeds, one fails with `authentication`, one ends in `paused_schema_drift`, one is `worker_lost` twice, a `dbt` test fails, and a `dbt` run is stopped by a normal restart of the worker and then succeeds
- **Then** they make 3, 1, 1, 2, 1, and 2 attempts. Of the four schedules whose sync fails at least once, only the first goes on to start `dbt`, exactly once. The first retry is not added before 60 seconds.

### AC-8: Busy Targets (FR-12)
- **Given** a manual sync that is running when the fire starts, and a second store connection that uploads a new `dbt` bundle while the scheduler adds `dbt` runs, 100 times
- **When** the scheduler loop runs
- **Then** the fire stays open without an error and its sync is added after the manual run finishes; after 24 hours of a busy target the fire fails with `TARGET_BUSY`. Every upload either finishes before the run is added, so that the run stores the new `bundleHash`, or returns HTTP `409` (`DBT_ALREADY_RUNNING`) and leaves the files unchanged.

### AC-9: Owners and Deletion (FR-1, FR-4, FR-8, FR-19, NFR-6)
- **Given** a schedule whose owner is disabled, a pipeline used by a second schedule, and a third schedule with finished fires
- **When** the first schedule becomes due, a different editor presses "Run now" on it later, the pipeline is deleted, and the third schedule is deleted
- **Then** the cron fire runs under the disabled owner and the manual fire under the other editor. The pipeline delete returns HTTP `409` with the ID of the second schedule, and succeeds after that schedule is deleted. The deleted schedule returns HTTP `404` on its own routes, its name can be used again, its fires stay in `activity/fires` with `deleted: true`, and `activity/changes` lists its creation and deletion. A database created by the previous release migrates with all runs intact.

### AC-10: Alerts on Changes Only (FR-14, FR-15)
- **Given** an hourly schedule with one destination
- **When** its fires end as success, failed, failed, `skipped_overlap`, failed, success
- **Then** exactly two alerts exist: `failed` and `recovered`. If it fails for 25 hours, one `still_failing` alert is added. A daily schedule that keeps failing creates one alert per day, and a recovery ends a `failed` alert that still waits. With `lateAfterMinutes: 30`, a fire open for 90 minutes creates one `late` alert.

### AC-11: Signed Delivery and Retries (FR-16)
- **Given** a test receiver on the allowlist that answers `500`, `302`, `429` with `Retry-After: 120`, then `204`
- **When** one alert is delivered with a test clock
- **Then** the receiver sees 4 attempts with the same `webhook-id`, each signature verifies against the raw body, the redirect target receives nothing, and the wait after `429` is at least 120 seconds. A receiver that never succeeds is tried 6 times and the delivery ends as `failed`.

### AC-12: Destination Protection (FR-17)
- **Given** no allowlist
- **When** destinations use `http://example.com`, `https://127.0.0.1`, `https://169.254.169.254`, `https://100.100.100.200`, `https://[::ffff:10.0.0.1]`, or a host that resolves to one public and one private address, or that changes to a private address between two attempts
- **Then** no connection is opened to any private address and the request or delivery reports "destination not allowed" without the resolved address.

### AC-13: Secrets Stay Secret (FR-13, NFR-3)
- **Given** a Slack destination and a sync that fails with an error containing the connector password
- **When** the alert is sent and the API, the SQLite file, and the logs are inspected
- **Then** none contains the Slack URL, the signing secret, or the password in plain text, and no alert contains the error text. An `editor` receives HTTP `403` on alert-destination routes.

### AC-14: Schedules UI (FR-18, FR-19)
- **Given** an `editor` in the SPA
- **When** Playwright creates a schedule, sees five upcoming times, runs it now against a source with a wrong password, and opens its history
- **Then** the fire is shown as failed with its error and a link to the run, the run names the schedule, and pausing and resuming update the next run time.

### AC-15: Idle Cost and Dependencies (NFR-2, NFR-4, NFR-7)
- **Given** 200 schedules that are not due
- **When** the loop runs 100 times with a test clock
- **Then** its p95 is below 50 ms in a release build, no fire is created, and `cargo audit` shows no warning that `main` does not show.

### AC-16: Alerts UI (FR-20)
- **Given** an `admin` in the SPA and a local test receiver on the allowlist
- **When** Playwright adds the destination, sends a test, and runs a schedule that fails
- **Then** the receiver gets both messages, the delivery is listed as sent, and the URL is not shown after saving.

### AC-17: Retention (NFR-5)
- **Given** finished fires with alert deliveries that are 91 days, 89 days, and 1 hour old
- **When** the loop runs with a test clock
- **Then** only the 91-day-old deliveries are deleted, and all fires and runs remain.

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
- EC-10: Calma is stopped normally → the scheduler loop ends at once and does not use up the shutdown time of a running sync. Open fires continue after the start (`FR-10`).
- EC-11: A `dbt` run is interrupted by two restarts → the fire fails after the second attempt and creates an alert.
- EC-12: The Calma process itself is stopped → it cannot send alerts. The README MUST recommend an external check of `GET /api/v1/health`.

---

## API Contracts

All routes are under `/api/v1`, use the existing `ApiError` envelope, and follow the existing CSRF rules. Schedule routes need `admin` or `editor`; alert routes need `admin`. Errors: `400 VALIDATION_ERROR`, `401 UNAUTHORIZED`, `403 FORBIDDEN`, `404 NOT_FOUND`, `409 CONFLICT`. `TARGET_BUSY` is a value of `errorCode` on a fire, not an HTTP error code.

- `GET /api/v1/schedules` → `ScheduleDto[]`
- `POST /api/v1/schedules` → `201` `ScheduleDto`
- `POST /api/v1/schedules/preview` → `{ occurrences: string[] }`
- `GET /api/v1/schedules/{id}` → `ScheduleDto`
- `PATCH /api/v1/schedules/{id}` → `ScheduleDto` (pause and resume use `paused`)
- `DELETE /api/v1/schedules/{id}` → `204`
- `POST /api/v1/schedules/{id}/run` → `202` `ScheduleFireDto`
- `GET /api/v1/activity/fires?scheduleId=&status=&from=&to=&cursor=&limit=50` → `Page<ScheduleFireDto>` (Spec 01B)
- `GET /api/v1/activity/changes` also accepts and returns the target type `schedule`
- `GET /api/v1/activity/runs` also returns `schedule: { id, name, deleted, fireId, attempt } | null` for each run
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
  ownerId?: string; // default: the creator
}

interface ScheduleDto extends Required<Omit<ScheduleInput, "ownerId">> {
  id: string;
  owner: UserRef; // Spec 01B
  nextFireAt: string | null; // null while paused
  lastFire: ScheduleFireDto | null;
  createdAt: string;
  updatedAt: string;
}

interface ScheduleFireDto {
  id: string;
  schedule: { id: string; name: string; deleted: boolean };
  scheduledFor: string;
  trigger: "cron" | "manual";
  startedBy: UserRef;
  status: "open" | "success" | "failed" | "cancelled" | "missed" | "skipped_overlap";
  errorCode: "RUN_FAILED" | "TARGET_BUSY" | null;
  runs: { kind: "sync" | "dbt"; runId: string; targetId: string; targetName: string; attempt: number; status: string; errorSummary: string | null }[];
  createdAt: string;
  finishedAt: string | null;
}

interface AlertDestinationInput {
  name: string;
  type: "webhook" | "slack";
  url?: string; // write-only; required on create
  signingSecret?: string; // write-only; required on create for webhook, 24–64 random bytes, base64, also with the prefix "whsec_"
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
  scheduleName: string;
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
  // Empty for a test message.
  data: {
    scheduleId: string;
    scheduleName: string;
    fireId: string;
    scheduledFor: string;
    status: string;
    errorCode: "RUN_FAILED" | "TARGET_BUSY" | null;
    failedRuns: { kind: string; runId: string; targetName: string; error: string }[]; // error: a fixed description, never the database text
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
| `dbt_project_id` | TEXT | Null, references `dbt_projects`; deletion is checked by the store (`FR-4`) |
| `dbt_command`, `dbt_select`, `dbt_exclude` | TEXT | Null when there is no `dbt` target |
| `alerts_enabled` | INTEGER | Not null, default 1 |
| `late_after_minutes` | INTEGER | Null, 1–1440 |
| `paused` | INTEGER | Not null, default 0 |
| `next_fire_at` | TEXT | Null while paused; not indexed, because each loop reads every schedule (`EC-2`) |
| `owner_id` | TEXT | Not null, references `users` |
| `created_at`, `updated_at` | TEXT | Not null |

### `schedule_syncs`

| Column | Type | Constraints |
|---|---|---|
| `schedule_id` | TEXT | References `schedules`; primary key with `pipeline_id` |
| `pipeline_id` | TEXT | References `sync_pipelines`; deletion is checked by the store (`FR-4`) |

### `schedule_fires`

| Column | Type | Constraints |
|---|---|---|
| `id` | TEXT | Primary key |
| `schedule_id` | TEXT | Not null, references `schedules` |
| `scheduled_for` | TEXT | Not null; unique with `schedule_id` |
| `trigger_kind` | TEXT | `cron` or `manual` |
| `triggered_by` | TEXT | Not null, references `users` (`FR-8`) |
| `status` | TEXT | Values of `ScheduleFireDto.status`; at most one `open` per schedule (partial unique index) |
| `error_code` | TEXT | Null |
| `targets_json` | TEXT | Not null; targets at the start of the fire (`EC-5`) |
| `created_at`, `finished_at` | TEXT | `finished_at` is null while open |

### Added columns

| Table | Column | Constraints |
|---|---|---|
| `sync_runs`, `dbt_runs` | `schedule_fire_id` TEXT | Null, references `schedule_fires` |
| `sync_runs`, `dbt_runs` | `schedule_attempt` INTEGER | Null; unique with `schedule_fire_id` and the pipeline or project |
| `sync_runs` | `error_class` TEXT | Null; `transient`, `authentication`, `validation`, `schema_drift`, `upstream`, `store`, or `worker_lost` |

`transient` covers failed and lost connections, host names that cannot be resolved, timeouts, the PostgreSQL codes `57P01`, `57P02`, `57P03`, `53300`, and class `08`, and from ClickHouse HTTP `502`, `503`, `504`, and `TOO_MANY_SIMULTANEOUS_QUERIES`. A sync may repeat all of these safely, because the cursor advances only on success and a full snapshot is swapped in at the end. `dbt_runs` needs no such column: `WORKER_LOST` and `SERVER_SHUTDOWN` are already stored as exact values of `error_summary`.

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
| `finished_at` | TEXT | Null while pending; start of the 90 days of `NFR-5` |

---

## Out of Scope

- OS-1: A general DAG, conditions, branching, and event triggers (D1). Two stages cover sync followed by `dbt`.
- OS-2: Backfill over a date range. Pipelines have no date window; `full_snapshot` and `dbt` full refresh exist.
- OS-3: Configurable retry counts, catch-up rules, and concurrency. Fixed values come first; add an option when a user needs it.
- OS-4: Email, Microsoft Teams, PagerDuty, and alert routing per schedule. The generic webhook can feed such tools.
- OS-5: Alerts for manual runs outside a schedule and for contract checks. The person who started a manual run sees its result.
- OS-6: Table freshness checks against source data. `lateAfterMinutes` covers late runs, not stale content.
- OS-7: Running several syncs in parallel, and merging the two worker implementations. Neither is needed for correct scheduling.
- OS-8: Dashboard refresh and report delivery. Dashboards query live data today.
- OS-9: Cancelling a running sync or a whole fire. Syncs cannot be cancelled today; a `dbt` run can, and that ends its fire (`FR-11`).
- OS-10: High availability. SQLite WAL needs all processes on one host.
