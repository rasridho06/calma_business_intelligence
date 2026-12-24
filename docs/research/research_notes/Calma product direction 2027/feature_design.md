# Feature design: scheduler, failure notifications, draft preview, read-only MCP

Pages opened 2026-12-24. "Cited Findings" are documented or locally verified facts; "Inferences" are recommendations (`REKOMENDASI`, based on the findings above them). Code paths are under `calma/crates/`.

## Schedule semantics

### Takeaway
Fire once for the newest missed time, never overlap, evaluate in an explicit time zone.

### Cited Findings

| Tool | Missed runs (default) | Overlap (default) | Time zone / DST |
|---|---|---|---|
| [Airflow 3](https://airflow.apache.org/docs/apache-airflow/stable/release_notes.html) | No backfill; changed in 3.0 to "reduce confusion for new users" | [Capped by `max_active_runs_per_dag`](https://airflow.apache.org/docs/apache-airflow/stable/configurations-ref.html) | See the DST bug below |
| Dagster | [Latest only; up to 5 for partitioned schedules](https://raw.githubusercontent.com/dagster-io/dagster/master/python_modules/dagster/dagster/_core/scheduler/scheduler.py) | Not checked | [UTC. Gap: next valid time. Repeated hour: daily runs at the second occurrence](https://docs.dagster.io/guides/automate/schedules/customizing-execution-timezone) |
| [Kestra](https://kestra.io/docs/workflow-components/triggers/schedule-trigger.md) | `ALL`; also `LAST`, `NONE` | No overlap | Gap: runs once, shifted. Repeated hour: daily runs once |
| dbt Cloud | Not found | [Serial; one queued run kept, older queued runs cancelled](https://docs.getdbt.com/docs/deploy/job-scheduler) | [UTC only, no DST adjustment](https://docs.getdbt.com/docs/deploy/deploy-jobs) |
| [Kubernetes CronJob](https://kubernetes.io/docs/concepts/workloads/controllers/cron-jobs/) | After more than 100 misses, warns and starts only the newest | `Allow` | Controller's local zone unless `timeZone` is set |
| [systemd](https://www.freedesktop.org/software/systemd/man/latest/systemd.timer.html) | `Persistent=false`: not recovered | Active unit is left running | DST not discussed |
| [Temporal](https://docs.temporal.io/schedule) | Catch-up window of one year | `Skip` | UTC, recommended |

Defaults that caused trouble:
- Kubernetes: the v1.32 page said that after 100 misses it ["does not start the Job"](https://raw.githubusercontent.com/kubernetes/website/release-1.32/content/en/docs/concepts/workloads/controllers/cron-jobs.md). A [correction on 2026-10-31](https://github.com/kubernetes/website/commit/5d730ecec11a6e717ac74752a99137acf86efb7c) says it still starts the newest. When the code changed is not established.
- Airflow computed some hourly cron times an hour early or late across DST until a fix [merged on 2026-10-29](https://github.com/apache/airflow/pull/75847).

### Inferences
- **Missed runs: `latest` (default) or `skip`.** Reason: an incremental sync resumes from its saved cursor, so ten catch-up runs do the work of one.
- **Lateness window: 24 h**, configurable. Older fires are recorded as `missed`.
- **Overlap: skip and record `skipped_overlap`.** One open fire per schedule.
- **Time zone: required IANA name, prefilled `UTC`.** Five-field cron, one-minute resolution. Preview the next five fires.
- **Pause:** creates no fires and lets open work finish. Resuming computes the next future time, with no catch-up.
- **Manual trigger:** allowed while paused; does not move the next fire time.
- **Backfill: out of scope.** Pipelines take no date window; use `full_snapshot` or dbt `full_refresh`.

### Gaps
- No primary incident postmortem about schedule defaults was found; evidence is release notes, issues and doc fixes.

## Exactly-once firing with SQLite

### Takeaway
Put a unique `(schedule_id, scheduled_for)` row and the queued run in one transaction. Enqueue is then exactly-once; execution is not, so jobs must be idempotent.

### Cited Findings
- **Solid Queue** (supports SQLite) inserts a row in the same transaction as the job, with a unique index on `task_key, run_at`. The guarantee holds only while those rows are kept — [README](https://github.com/rails/solid_queue).
- **River** keeps the schedule in the leader's memory. It documents that a leader change around midnight can skip a nightly job; persisted run times are a paid feature — [docs](https://riverqueue.com/docs/periodic-jobs).
- **Oban** inserts only from the leader — [docs](https://hexdocs.pm/oban/periodic_jobs.html). Its Lifeline plugin may rescue jobs that are still executing and "cause duplicate execution" — [docs](https://hexdocs.pm/oban/Oban.Lifeline.html).
- **SQLite WAL** does not work over a network filesystem, and queries can still return `SQLITE_BUSY` — [docs](https://www.sqlite.org/wal.html).

Current code (read 2026-12-24):
- A partial unique index allows one queued or running row per pipeline and per dbt project (`calma-store/migrations/0002_m3_sync_engine.sql:55`, `0004_spec02_dbt_lineage.sql:55`). A second enqueue gets 409.
- `enqueue_sync_run` and `enqueue_dbt_run` each open their own `BEGIN IMMEDIATE` (`calma-store/src/sqlite.rs:1015`, `:3196`), so a fire row cannot yet join the transaction.
- `triggered_by` is `NOT NULL REFERENCES users` in both run tables.
- Leases use wall-clock time with a 30 s stale threshold (`calma-sync/src/worker.rs:17-19`, `sqlite.rs:1144`).

### Inferences
- Add `schedules(next_fire_at, …)` and `schedule_fires(schedule_id, scheduled_for, status, …, UNIQUE(schedule_id, scheduled_for))`. Store UTC instants.
- Refactor both enqueue functions to accept an open transaction. The unique key replaces leader election.
- Clock moves back: the unique key blocks a second fire. Clock jumps forward and is corrected: `next_fire_at` may be stranded far ahead, so each tick must reset it when it is later than the next cron time from now.
- A forward jump over 30 s can also reap a healthy run. `HIPOTESIS (belum diuji)`: test with an injected clock.
- Run scheduled jobs as the schedule's owner, and add nullable `schedule_fire_id`. If the owner is disabled, fail the fire visibly.

### Gaps
- Temporal's deduplication internals were not examined.

## Retries

### Takeaway
Retry only transient failures, at one layer, as a new run row. The cursor advances only on success, so a sync retry resumes correctly.

### Cited Findings
- Retries multiply across layers: three tries at each of five layers can raise database load 243x. Use backoff with jitter, and retry side effects only when idempotent — [AWS](https://aws.amazon.com/builders-library/timeouts-retries-and-backoff-with-jitter/).
- Solid Queue deliberately does not retry jobs whose process died, because the job may be what killed it — [README](https://github.com/rails/solid_queue).
- Locally, `last_cursor_value` changes only on success, in the completion transaction (`sqlite.rs:1169`). `SyncError` distinguishes validation, schema drift, connection and authentication (`calma-sync/src/error.rs:20`), but the run row stores only `error_summary` text.

### Inferences
- Persist an `error_class`.

| Class | Retry |
|---|---|
| Connection, timeout, upstream overload | 2 retries, about 1 and 5 min, with jitter |
| `WORKER_LOST` | 1 retry |
| Validation, authentication, schema drift, unsupported column | None |
| dbt model or test failure, cancelled | None |

- Read the cursor when the retry is enqueued, not from the failed run.
- Downstream work waits for the final attempt.

### Gaps
- Whether `Upstream(String)` cleanly separates transient from permanent errors is `BELUM DIVERIFIKASI`.

## Dependencies: "run dbt after these syncs"

### Takeaway
A fixed two-stage schedule (N syncs, then at most one dbt run) is enough for this scope. Fan-in is needed from day one; a general DAG is not.

### Cited Findings
- Databricks: a trigger watches 1–10 jobs, defaults to success, and fires after *all* have a new completion. Extra completions collapse — [docs](https://docs.databricks.com/aws/en/jobs/job-completion-triggers.md).
- Airflow: multi-asset schedules wait for every asset. Single-asset schedules changed in 3.4 (2026-11-06) from batching events to one run per event, with an opt-out — [release notes](https://airflow.apache.org/docs/apache-airflow/stable/release_notes.html).
- Fivetran: integrated scheduling ties syncs and transformations into one pipeline, so a two-hour transformation delays an hourly sync — [docs](https://fivetran.com/docs/transformations/transformation-scheduling).
- dbt Cloud describes "an upstream job" in the singular — [docs](https://docs.getdbt.com/docs/deploy/deploy-jobs). A user combining different cadences reported duplicate runs — [forum](https://discourse.getdbt.com/t/does-dbt-cloud-support-more-than-one-job-dependency/16980).

### Inferences
- **Barrier per fire, not per event.** When all syncs succeed, enqueue dbt once in the same transaction.
- Any final sync failure, or `paused_schema_drift`, sets dbt to `skipped_upstream` and the fire to `failed`.
- A 409 from a manual run must not lose work: keep that child `pending` and retry each tick until the lateness window ends.
- Manual syncs do not trigger dbt; use "Run this schedule now".
- Move to a DAG only when users need a third stage or partial reruns.

### Gaps
- No vendor document expressing regret about simple chains was found.

## Failure notifications

### Takeaway
Write an outbox row in the transaction that ends the run, deliver separately, and alert on state changes.

### Cited Findings
- **Signing:** Standard Webhooks defines an ID that is stable across retries, a timestamp and a signature. It advises backoff over days, a 15–30 s timeout, and treating 3xx as failure — [spec](https://github.com/standard-webhooks/standard-webhooks/blob/main/spec/standard-webhooks.md).
- **Slack:** the webhook URL is itself a secret — [docs](https://docs.slack.dev/messaging/sending-messages-using-incoming-webhooks). Limit is about one message per second per channel; 429 carries `Retry-After` — [docs](https://docs.slack.dev/apis/web-api/rate-limits).
- **Fatigue:** Grafana groups by rule and defaults to a 30 s wait, 5 min group interval and 4 h repeat — [docs](https://grafana.com/docs/grafana/latest/alerting/fundamentals/notifications/group-alert-notifications/).
- **SSRF advisories, 2026:**
  - MLflow webhooks validated only the first URL, then followed redirects — [CVE-2026-64849](https://api.osv.dev/v1/vulns/CVE-2026-64849).
  - Chartbrew resolved DNS twice — [CVE-2026-61743](https://api.osv.dev/v1/vulns/CVE-2026-61743). Budibase had the same flaw — [CVE-2026-54353](https://api.osv.dev/v1/vulns/CVE-2026-54353).
- Locally, `ensure_host_allowed` permits every host when no allowlist is set, and returns no resolved address to pin (`calma-connector/src/allowlist.rs:29`).

### Inferences
- **Emit from every terminal path:** `complete_*`, both reapers (`sqlite.rs:1144`, `:3644`) and drift pauses. Otherwise `WORKER_LOST` is missed.
- **When:** first final failure, a reminder every 24 h while failing, and recovery. One message per fire. User cancellations are silent.
- **Channels:** signed generic webhook and Slack first; email later.
- **Payload:** thin. IDs, name, status, sanitised error, times, link; no rows or SQL.
- **Delivery:** 6 attempts over about 8 h, 15 s timeout. Failed deliveries are visible and can be resent.
- **SSRF:** do not reuse the connector check as is. Block private, loopback and link-local addresses by default, with a separate allowlist. Validate every resolved address, pin it for the connection, and disable redirects. reqwest 0.12 has `resolve_to_addrs`. Never return the response body.
- Encrypt URLs and signing secrets; admins only.
- A stopped process cannot report itself: document an external health check.

### Gaps
- Email delivery was not researched.

## Draft preview

### Takeaway
Send the draft in the request body, run it through the same guard, compiler and caps as saved assets, and store nothing.

### Cited Findings
- **Metabase** runs ad-hoc queries through [`POST /api/dataset`](https://www.metabase.com/docs/latest/api/dataset.md). Defaults are [2,000 raw or 10,000 aggregated rows](https://raw.githubusercontent.com/metabase/metabase/master/src/metabase/query_processor/middleware/constraints.clj), and a [20-minute timeout](https://www.metabase.com/docs/latest/configuring-metabase/environment-variables).
- **Superset's** client aborts superseded requests, drops stale responses, and sends a client ID so the server can cancel the database query — [source](https://github.com/apache/superset/blob/master/superset-frontend/src/components/Chart/chartAction.ts).
- **Rill** limits interactive SQL to 10,000 rows — [docs](https://docs.rilldata.com/reference/project-files/rill-yaml).
- **Counter-example:** before 6.0.0, Superset checked access when creating a dataset, but overwriting an existing dataset's SQL bypassed the check — [CVE-2026-23982](https://openwall.com/lists/oss-security/2026/02/24/6).
- Locally, dataset preview and chart data read HEAD only (`calma-api/src/routes/workspace.rs:485`, `:562`). Hard caps are 60 s, 50,000 rows and 20 MiB (`calma-core/src/config.rs:22-26`). The preview handler sets whichever response arrives last, with no abort or sequence check (`calma/web/src/BiStudioPanel.tsx:516`).

### Inferences
- Add one endpoint taking an optional draft dataset, metrics and chart, resolving missing references from HEAD. Admin and editor only; they can already run guarded SQL.
- Authorise the *submitted* connector and SQL, never a stored ID's earlier approval.
- Defaults: 50 rows for datasets, 10 s timeout, one active preview per user and panel.
- The client aborts the old request and ignores responses whose draft hash is not current.
- On disconnect, cancel in the database; keep the timeout as fallback.

### Gaps
- Whether dropping the request stops the query in PostgreSQL and ClickHouse is `BELUM DIVERIFIKASI`; container-test it.
- Lightdash's and Rill's unsaved-query flows were not confirmed.

## Read-only MCP server

### Takeaway
Feasible but last. Expose metric queries, not SQL. "Read-only" does not stop data leaking through prompt injection.

### Cited Findings
- The current specification I found is **2026-07-28**. It removes sessions, the `initialize` handshake and the GET stream — [changelog](https://modelcontextprotocol.io/specification/2026-07-28/changelog).
- HTTP servers must validate `Origin` and should bind to localhost when local — [transport](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http).
- Authorization is optional overall. HTTP servers should follow its OAuth 2.1 rules; stdio should take credentials from the environment — [authorization](https://modelcontextprotocol.io/specification/2026-07-28/basic/authorization).
- The official Rust SDK, `rmcp`, implements 2026-07-28 — [README](https://github.com/modelcontextprotocol/rust-sdk). Version 3.17.0 is dated 2026-12-22 — [crates.io](https://crates.io/api/v1/crates/rmcp).
- **Vulnerability:** the reference Postgres server's read-only transaction was bypassed with `COMMIT; DROP SCHEMA …` because the driver accepted several statements. Archived July 2025 — [Datadog](https://securitylabs.datadoghq.com/articles/mcp-vulnerability-case-study-SQL-injection-in-the-postgresql-mcp-server/).
- **Prompt injection:** researchers showed stored text making an agent leak private Supabase rows. Supabase reports no customer incident, but calls injection the top concern even when read-only — [Supabase](https://supabase.com/blog/defense-in-depth-mcp).
- Metabase runs calls with the user's permissions — [docs](https://www.metabase.com/docs/latest/ai/mcp). Rill's AI tools default to 25 rows, maximum 250 — [docs](https://docs.rilldata.com/reference/project-files/rill-yaml).

### Inferences
- Four tools: list datasets, describe dataset, list metrics, query metric. Published content only. No SQL tool, no writes.
- Start with stdio and a revocable read-only token. Tokens are new work: the API uses session cookies today. Defer remote HTTP.
- Off by default; 25 rows, maximum 250; audit each call; regression-test `COMMIT; …`.

### Gaps
- Demand was not assessed.

## Rust cron and time-zone crates

### Takeaway
Use `croner` with `chrono-tz`, pinned exactly and covered by DST tests. The popular `cron` crate skips or doubles daily jobs.

### Cited Findings
- Local test, 2026-12-24, America/New_York, 2027 transitions:

| Expression | `croner` 5.1.2 | `cron` 0.17.0 |
|---|---|---|
| `30 2 * * *`, spring gap | Runs at 03:00 | **No run** |
| `30 1 * * *`, repeated hour | Once, first occurrence | **Twice** |
| `*/30 2 * * *`, spring gap | No run | No run |

- Croner is active but moving fast: 5.0.0 on 2026-11-22, 5.1.2 on 2026-12-23 — [changelog](https://github.com/Hexagon/croner-rust/blob/main/CHANGELOG.md). Version 4.0.2 ran a daily London midnight job twice on the spring change; closed 2026-11-04 — [issue 67](https://github.com/Hexagon/croner-rust/issues/67).
- Latest releases per crates.io: [`cron`](https://crates.io/api/v1/crates/cron) 0.17.0 (2026-06-18), [`jiff`](https://crates.io/api/v1/crates/jiff) 1.1.1 (2026-12-09), [`chrono-tz`](https://crates.io/api/v1/crates/chrono-tz) 0.10.4 (2025-07-11).

### Inferences
- The workspace already uses `chrono`; `jiff` would add a second time type.
- Turn the rows above, plus London midnight, into golden tests.

### Gaps
- `jiff-cron` and croner's `jiff` backend were not tested.
