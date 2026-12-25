# Calma Spec 01B — Process Tracking Foundation

- **Author:** rasridho06 (with Claude)
- **Date:** 2026-12-24
- **Status:** Approved (2026-12-24, including decisions D1–D4; `FR-14` added 2026-12-25)
- **Reviewers:** rasridho06
- **Amends:** `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (`FR-6`, `FR-11`) and `docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md` (`FR-1`)
- **Blocks:** `docs/superpowers/specs/2026-12-24-calma-spec-03-scheduling-alerts.md`

---

## Context

Calma's goal is that every ELT/ETL process, in any direction between databases, is documented and tracked. Today the record is incomplete. A sync pipeline has a creator but no description and no owner (`calma/crates/calma-store/migrations/0002_m3_sync_engine.sql`). An update writes an audit event that holds only `mode` and `schemaPolicy`, so nobody can see that the source table or the primary key changed, or what the old value was (`calma/crates/calma-api/src/routes/sync_pipelines.rs:520-531`). `connector.update` and `dbt_project.update` have the same gap. The event is also written after the change is committed, so a crash between the two leaves a change without a record.

Deleting removes history. `sync_runs` and `dbt_runs` use `ON DELETE CASCADE`, so deleting a pipeline or a `dbt` project deletes all its runs. A check on 2026-12-24 against the real migrations confirmed this: one run before the delete, none after it. Nothing reads `audit_events` outside tests, so even the events that exist cannot be seen in the product.

The same check ruled out the obvious fix. Rebuilding `sync_pipelines` to remove the cascade also deletes every run, because `PRAGMA foreign_keys = OFF` has no effect inside a transaction and dropping the parent table triggers the cascade. Marking a row as deleted keeps the runs, needs only added columns, and lets the name be used again. This spec therefore changes what "delete" does and leaves the foreign keys alone.

This comes before scheduling because schedules, new sync directions, and new databases all create more processes and runs. Building the record first means that each of them is tracked from its first day.

### Delivery Milestones

| Milestone | Scope | FRs | Exit Gate (ACs) |
|---|---|---|---|
| **M1 — Record** | Migration, description and owner, complete change history, runs that survive deletion, what each run used | FR-1 to FR-10 | AC-1 to AC-8 |
| **M2 — Show** | Activity API and screen | FR-11 to FR-14 | AC-9 to AC-12 |

### Owner Decisions

Approval of this spec also approves these choices:

| # | Decision | Alternative |
|---|---|---|
| D1 | Deleting a process hides it and stops it, but keeps its record | Real deletion after a separate export |
| D2 | Changes are recorded in the existing `audit_events` table | Move pipelines into workspace commits, which adds diff and rollback but replaces every pipeline write route |
| D3 | A description is optional; the owner defaults to the creator | Require a description, which blocks existing scripts that create pipelines |
| D4 | Change and run history is kept without a time limit | A retention period, once the size of a real database shows the need |

---

## Functional Requirements

In this spec a **process** is a sync pipeline or a `dbt` project. A **tracked object** is a process or a connector.

### Documentation
- FR-1: Every process MUST have a description (0–2,000 characters, default empty) and an owner. The owner MUST default to the creator, and existing processes MUST get their creator as owner. `admin` and `editor` MUST be able to change both. A new owner MUST be an enabled user with the `admin` or `editor` role; otherwise the request MUST fail with HTTP `400` (`VALIDATION_ERROR`).
- FR-2: Changing only the name, description, or owner of a sync pipeline MUST NOT reset its cursor or schema snapshot.

### Change History
- FR-3: Creating, updating, or deleting a tracked object, switching whether a table may be queried, and uploading a file, bundle, or artifact MUST write exactly one audit event with the actor, the time, the action, the object's ID, and its name at that time.
- FR-4: The event of an update MUST list every changed field with its value before and after, including a cursor that the update reset. The event of a creation or deletion MUST contain the full definition. An update that changes nothing MUST NOT write an event.
- FR-5: The event MUST be written in the same transaction as the change. The value before the change MUST be read inside that transaction, so that two simultaneous updates each record the value they really replaced.
- FR-6: A definition in the history MUST contain only fields that the object's own API response shows. A password change MUST be recorded as `passwordChanged: true` without any value. No route or background task may change or delete audit events.

### Run History
- FR-7: Deleting a process MUST keep its runs, its `dbt` node results, and its audit events. The object MUST disappear from every existing list and return HTTP `404` on every existing route, MUST NOT run again, and its name MUST be available for a new object. Deleting a `dbt` project MUST still remove its files and its node catalog. The existing HTTP `409` rules for active runs MUST stay.
- FR-8: Deleting a connector MUST erase its stored password, its discovered tables, and its uploaded files, and MUST keep its name, type, and address for the history. A deleted process MUST NOT block the deletion of a connector. A live pipeline, dataset, or `dbt` project MUST still block it with HTTP `409` (`CONFLICT`).
- FR-9: Every new sync run and `dbt` run MUST store the definition it was queued with, including the names and types of its connectors. For a `dbt` project this includes `bundleHash`, which is null for a `local_path` project. A later edit MUST NOT change it.
- FR-10: A sync run MUST store the columns it added to the target table, also when the run fails after adding them.

### Showing the Record
- FR-11: `GET /api/v1/activity/changes` and `GET /api/v1/activity/runs` MUST return changes and runs of all processes, newest first, including deleted ones, with filters by process, user, and time, and with paging that neither repeats nor skips a row when new rows arrive. Runs MUST also be filterable by status and MUST show who started them. Only `admin` and `editor` MUST have access. Events about users and sign-in MUST NOT be returned.
- FR-12: The SPA MUST provide an Activity screen for `admin` and `editor` with a Runs view and a Changes view. A run MUST show its process, status, start time, duration, row counts, user, error, added columns, and the definition it used. A change MUST show each field before and after. Deleted processes MUST be marked "Deleted" in text.
- FR-13: The pipeline form MUST offer description and owner, and each pipeline MUST link to its own activity.
- FR-14: `GET /api/v1/owners` MUST return the ID and name of every enabled `admin` and `editor`, so that an `editor` can choose an owner. It MUST NOT return email addresses, and only `admin` and `editor` MUST have access.

---

## Non-Functional Requirements

- NFR-1: **Upgrade safety:** The migration MUST be a new numbered file that only adds columns, indexes, and values for the new columns. It MUST NOT drop, rename, or rebuild a table. A database from the previous release MUST keep every run and event.
- NFR-2: **Read speed:** With 100,000 runs and 100,000 events, a page of 50 rows with any single filter MUST return in `< 200 ms` p95 on local storage in a release build. The result MUST be recorded with its date and commit.
- NFR-3: **Write cost:** Recording a change or a run definition MUST add `< 5 ms` p95 to the request, measured over 500 requests in a release build.
- NFR-4: **Secrecy:** Passwords, session tokens, and `CALMA_MASTER_KEY` MUST NOT appear in the history, in API responses, or in logs, in plain or encrypted form.
- NFR-5: **Direction-neutral record:** Field names and values in the history MUST NOT assume PostgreSQL as source or ClickHouse as target. Adding a direction or a database MUST NOT need a migration of the history.
- NFR-6: **Accessibility:** The Activity screen MUST be usable with the keyboard alone, and status and change type MUST be text, not only colour.
- NFR-7: **Dependencies:** This spec MUST NOT add a crate or an npm package.

### Measured

2026-12-25, commit `ebc1349`, release build, AMD Ryzen 5 5600U with a local NVMe disk, 100,000 runs and 100,000 events, three rounds of `ac_11_speed` in `calma-api/tests/spec01b_api_tests.rs`:

| Requirement | Limit | Result (p95) |
|---|---|---|
| NFR-2, 23 filters and pages, 100 reads each | 200 ms | Slowest: 144 ms (changes of one object that has few events). Without a filter: 3 ms |
| NFR-3, editing a pipeline, 500 with and 500 without the event | 5 ms more | 0.0 to 3.7 ms more; median 0.1 to 0.2 ms more |
| NFR-3, starting a run, 500 against the statements used before this spec | 5 ms more | -2.3 to 3.1 ms more; median 1.1 to 1.4 ms more |

The spread comes with the disk: both sides of each comparison vary between rounds.

---

## Acceptance Criteria

### AC-1: Description and Owner (FR-1, FR-2)
- **Given** an incremental pipeline with a saved cursor, and a disabled user, a `viewer`, and an `editor`
- **When** an `editor` sets a description and makes the second `editor` the owner, then tries the disabled user, the `viewer`, an unknown ID, and a description of 2,001 characters
- **Then** the first request succeeds and the cursor is unchanged, and each of the others returns HTTP `400` with `VALIDATION_ERROR` and changes nothing.

### AC-2: Every Changed Field Is Recorded (FR-3, FR-4)
- **Given** an incremental pipeline with cursor value `100`
- **When** an `editor` changes the source table and the batch size in one request, and then sends the same request again
- **Then** one event exists; it lists `sourceTable`, `batchSize`, and `lastCursorValue` (`"100"` to null) with both values and no other field; the second request writes no event.

### AC-3: Every Kind of Change (FR-3, FR-4)
- **Given** an empty workspace
- **When** a connector, a pipeline, and a `dbt` project are created, updated, and deleted, a table is made queryable, and a file, a bundle, and an artifact are uploaded
- **Then** each action has exactly one event with the actor and the object's name at that time, and the creation and deletion events contain the full definition.

### AC-4: Change and Record Together (FR-5)
- **Given** a store in which inserting an audit event fails
- **When** a pipeline is updated and another is deleted
- **Then** both requests fail and both pipelines are unchanged. In a second test, 50 pairs of simultaneous updates to one field produce a history in which each value before equals the previous value after.

### AC-5: History Without Secrets (FR-6, NFR-4)
- **Given** a connector with a known password
- **When** the password is changed, the connector is updated in other fields, and it is deleted
- **Then** neither password appears in `audit_events`, in the activity responses, or in the logs; the change shows `passwordChanged: true`; and the password columns of the deleted connector are null.

### AC-6: Runs Survive Deletion (FR-7, FR-8)
- **Given** a pipeline with three finished runs and a `dbt` project with one run and its node results, on the same connector
- **When** both are deleted, a new pipeline is created with the old name, that pipeline is deleted, and the connectors are deleted
- **Then** all runs, node results, and events are still returned by the activity routes with their original names; the old IDs return HTTP `404` on every existing pipeline, project, and connector route, including run, update, and delete; and every request succeeds. While a run is active, the delete returns HTTP `409` as before.

### AC-7: A Run Knows What It Ran (FR-9, FR-10)
- **Given** real PostgreSQL and ClickHouse, and a pipeline that adds new columns automatically
- **When** it runs, its batch size is changed, a column is added at the source, and it runs twice more, the last time with the target failing after the column was added
- **Then** the first run still shows the old batch size, the later runs show the new one, each run that added the column names it, and each run shows the names and types of both connectors.

### AC-8: Upgrade Keeps Everything (NFR-1)
- **Given** a database file created by the previous release with pipelines, projects, runs, and events
- **When** the new release starts on it
- **Then** the number of runs and events is unchanged, every process has its creator as owner, runs from before the upgrade show "Definition not recorded", and the migration file contains no `DROP`, `RENAME`, or `CREATE TABLE`.

### AC-9: Activity API (FR-11, NFR-5)
- **Given** 120 runs across two pipelines and one `dbt` project, several with the same creation time, and one pipeline deleted
- **When** the caller reads all pages of 50 while new runs are added, and then filters by process, status, user, and time
- **Then** each of the 120 runs appears exactly once, filters return only matching rows, and field names do not mention PostgreSQL or ClickHouse. A `viewer` receives HTTP `403`, and no sign-in or user event is returned to any role.

### AC-10: Activity Screen (FR-12, FR-13, NFR-6)
- **Given** an `editor` in the SPA with one failed run and one edited pipeline
- **When** Playwright opens Activity from the pipeline using only the keyboard, opens the failed run, switches to Changes, and then deletes the pipeline
- **Then** the run shows its error, user, and definition; the change shows the old and the new value; and after the deletion both remain, marked "Deleted".

### AC-11: Speed and Dependencies (NFR-2, NFR-3, NFR-7)
- **Given** a release build and a database with 100,000 runs and 100,000 events
- **When** the pages are read 100 times per filter and 500 pipeline updates are made with and without recording
- **Then** the limits of `NFR-2` and `NFR-3` hold, and `Cargo.lock` and `package-lock.json` list no new package.

### AC-12: Choosing an Owner (FR-14)
- **Given** an `admin`, an enabled and a disabled `editor`, and a `viewer`
- **When** each enabled user requests the owners
- **Then** the `admin` and the `editor` receive exactly the `admin` and the enabled `editor`, with ID and name and no email address, and the `viewer` receives HTTP `403`.

---

## Edge Cases

- EC-1: A pipeline is deleted while another request updates it or adds a run → the later request returns HTTP `404`; no run is added to a deleted pipeline.
- EC-2: The owner is disabled later → the process keeps running when started by hand and shows the owner as "Disabled". Scheduled runs follow Spec 03 `FR-8`.
- EC-3: A connector is renamed or deleted after a run → the run keeps the connector name it stored.
- EC-4: A dashboard published from an older commit uses a deleted connector → existing rules apply; a deleted connector behaves exactly like a missing one.
- EC-5: SQLite is busy or the disk is full while a change is saved → neither the change nor the event is saved, and the request returns the existing error.
- EC-6: The process stops after removing the files of a deleted `dbt` project or connector but before the transaction, or the reverse → the transaction MUST come first, so that at worst unused files remain.
- EC-7: A cursor value or description contains HTML → the screen shows it as text.
- EC-8: ClickHouse stops answering after a column was added → the run ends as failed and still names the added column (`FR-10`).

---

## API Contracts

All routes are under `/api/v1`, need `admin` or `editor`, are registered in the `guard_writer` group, and use the existing `ApiError` envelope. Errors: `400 VALIDATION_ERROR`, `401 UNAUTHORIZED`, `403 FORBIDDEN`, `404 NOT_FOUND`, `409 CONFLICT`.

- `GET /api/v1/activity/changes?targetType=&targetId=&userId=&from=&to=&cursor=&limit=50` → `Page<ChangeDto>`
- `GET /api/v1/activity/runs?kind=&processId=&status=&userId=&from=&to=&cursor=&limit=50` → `Page<RunDto>`
- `GET /api/v1/owners` → `UserRef[]`
- `POST` and `PATCH` on `/api/v1/sync-pipelines` and `/api/v1/dbt-projects` also accept `ProcessDocs`
- `SyncPipelineDto` and `DbtProjectDto` also return `ProcessDocsDto`
- `DELETE` routes keep their path, status codes, and `409` rules; only their effect changes (`FR-7`, `FR-8`)

`limit` is 1–200. `cursor` is an opaque value from the previous page.

```typescript
interface ProcessDocs {
  description?: string; // at most 2,000 characters
  ownerId?: string;
}

interface ProcessDocsDto {
  description: string;
  owner: UserRef;
}

interface UserRef {
  id: string;
  name: string;
  disabled: boolean;
}

interface Page<T> {
  items: T[];
  nextCursor: string | null;
}

interface ChangeDto {
  id: string;
  at: string;
  user: UserRef | null;
  action: string; // for example "sync_pipeline.update"
  target: { type: "sync_pipeline" | "dbt_project" | "connector"; id: string; name: string; deleted: boolean };
  changes: { field: string; before: unknown; after: unknown }[]; // updates
  definition: Record<string, unknown> | null; // creations and deletions
  passwordChanged: boolean;
}

interface RunDto {
  id: string;
  kind: "sync" | "dbt";
  process: { id: string; name: string; deleted: boolean };
  runSeq: number;
  status: "queued" | "running" | "success" | "failed" | "cancelled" | "paused_schema_drift";
  startedBy: UserRef;
  createdAt: string;
  startedAt: string | null;
  finishedAt: string | null;
  error: string | null;
  definition: RunDefinition | null; // null for runs from before this spec
  sync: { rowsRead: number; rowsWritten: number; bytesWritten: number; cursorBefore: string | null; cursorAfter: string | null; addedColumns: { name: string; type: string }[] } | null;
  dbt: { command: string; modelsSucceeded: number; modelsFailed: number; testsPassed: number; testsFailed: number } | null;
}

interface RunDefinition {
  source: { connectorId: string; connectorName: string; connectorType: string } | null; // null for dbt
  target: { connectorId: string; connectorName: string; connectorType: string };
  settings: Record<string, unknown>; // the remaining fields of the process DTO
}
```

Events written before this spec have no `changes`. They are returned with an empty list, and the screen shows "Details not recorded".

---

## Data Models

The migration adds columns and indexes to existing tables and creates no table.

| Table | Column | Constraints |
|---|---|---|
| `sync_pipelines`, `dbt_projects` | `description` TEXT | Not null, default `''` |
| `sync_pipelines`, `dbt_projects` | `owner_id` TEXT | References `users`. Nullable in SQL, because SQLite cannot add a required reference; the migration sets it to `created_by`, and the store never writes null |
| `sync_pipelines`, `dbt_projects`, `connectors` | `deleted_at` TEXT | Null while the object exists |
| `sync_pipelines`, `dbt_projects`, `connectors` | `deleted_name` TEXT | Null while the object exists; then the original name. `name` becomes `deleted:` plus a new random UUID, which frees the unique name |
| `sync_runs`, `dbt_runs` | `definition_json` TEXT | Null for older runs; `RunDefinition`, written when the run is queued |
| `sync_runs` | `added_columns_json` TEXT | Not null, default `'[]'` |

### Content of `audit_events.details_json`

| Action | Content |
|---|---|
| Create, delete | `{ name, definition }` |
| Update | `{ name, changes: [{ field, before, after }], passwordChanged }` |
| Upload, table switch | The existing keys, plus `name` |

### Indexes

| Table | Columns | Used by |
|---|---|---|
| `audit_events` | `target_type`, `target_id`, `created_at` | Changes of one object |
| `sync_runs`, `dbt_runs` | `created_at`, `id` | Newest runs and paging |

Every existing query on the three object tables MUST ignore rows whose `deleted_at` is set, except the activity queries. On 2026-12-24, 24 lines of `calma/crates/calma-store/src/sqlite.rs` named these tables after `FROM`, `UPDATE`, or `INTO`; the implementation MUST check each of them and any `JOIN`.

---

## Out of Scope

- OS-1: Lineage between tables, processes, and dashboards — Spec 02 M3. This spec provides the stable IDs and names that it needs.
- OS-2: Restoring a deleted process, or returning a pipeline to an earlier definition. The history shows the old values, which can be entered again.
- OS-3: New sync directions and databases. They get their own spec; `NFR-5` prepares for them.
- OS-4: Tags, folders, custom fields, and required approval of changes. Add them when a user needs them.
- OS-5: Deleting old history and exporting it (D4). `calma backup` already includes these tables.
- OS-6: A tamper-proof log. Anyone who can write to the SQLite file can change it.
- OS-7: Showing workspace commits in Activity. The version history of BI assets already has its own screen.
