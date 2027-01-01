# Calma Spec 04 — Usable Query Console

- **Author:** rasridho06 (with Claude)
- **Date:** 2026-12-27
- **Status:** Approved (owner, 2027-01-01; OD-1 to OD-5 as recommended)
- **Amended:** 2027-01-01, after the review of QC-1 (FR-2, FR-5, FR-7 to FR-9, FR-11, EC-1, EC-6, EC-11, API Contracts)
- **Reviewers:** rasridho06 (approved)
- **Research:** `docs/research/reports/Calma query console usability.md`
- **Mockups:** `docs/design/query-console/` (`01` to `07`, PNG)

---

## Context

The Query Console runs guarded read-only SQL but gives no help writing it. It is a plain `textarea` with a connector list, two number inputs and a result table (`calma/web/src/QueryConsole.tsx`). There is no highlighting, autocomplete, schema browser, run-selection, cancel, export or history.

Three problems lose work or mislead. The tab is unmounted when the user switches to another tab (`calma/web/src/App.tsx`, `activeTab === "query" && <QueryConsole>`), so the typed SQL is lost. The guard rejects more than one statement (`crates/calma-connector/src/sqlguard.rs`), and there is no way to run only part of the text. Every returned row is put into the DOM, although the server allows 50,000 rows.

Metabase, Superset SQL Lab and Redash all offer a schema browser, autocomplete, run-selection and export. The connector list response already carries tables, columns, types, primary keys, row counts and `isQueryable`, so the first two need no new endpoint.

Calma's purpose is that data work is documented and tracked. Ad-hoc queries currently leave no record. This spec therefore adds server-side history and named saved queries after the editing basics.

---

## Delivery Milestones

| Milestone | Content | Backend change | Requirements |
|---|---|---|---|
| **QC-1** Write and run comfortably | Editor, schema browser, autocomplete, run selection, cancel, draft, error position, limits, export, pagination | Large integers as text | FR-1 to FR-12 |
| **QC-2** Keep a record | Query history and saved queries | Migration `0008`, new endpoints | FR-13 to FR-19 |

Each milestone is one pull request and is usable on its own.

### Owner Decisions

Each has a recommended default. Approving the spec approves the defaults unless changed.

| # | Question | Recommended default |
|---|---|---|
| OD-1 | Add `codemirror` and `@codemirror/lang-sql` (MIT, about 150 KB gzip, loaded only on the console)? The CodeMirror packages that the code imports are listed as direct dependencies too. | Yes |
| OD-2 | How long to keep query history? | 90 days and at most 1,000 entries per user |
| OD-3 | Who reads history? | Each user their own; admins read all |
| OD-4 | Saved queries in a simple table, or as a versioned workspace asset (commit, publish, rollback)? | Simple table now. Versioning is a later spec. |
| OD-5 | Who sees saved queries? | All admins and editors read and run; only the owner or an admin changes or deletes |

---

## Functional Requirements

### QC-1: Editor
- FR-1: The console MUST use a code editor with SQL highlighting and line numbers. It MUST use the PostgreSQL dialect for `postgres` connectors and a standard SQL dialect with added keywords for `clickhouse` and `local_file`.
- FR-2: A schema browser MUST list the selected connector's schemas, tables and columns with type and primary-key mark, with a search box over table and column names. Clicking a name MUST insert the quoted identifier at the cursor and MUST NOT run a query. Quoting MUST use backticks for ClickHouse and double quotes otherwise, and MUST escape the quote character. The schema MUST be added when the table is outside the default schema or when another schema has a table with the same name. For `local_file` the table name MUST be inserted in lower case, because DataFusion registers it so.
- FR-3: For a non-admin, tables with `isQueryable = false` MUST be shown as not available and MUST NOT be offered by autocomplete.
- FR-4: Autocomplete MUST offer keywords, table names and column names from the catalog, including columns after a table alias. It MUST also work when text follows the cursor.
- FR-5: `Ctrl/Cmd+Enter` MUST run the selection when there is one, otherwise the statement at the cursor. The button label MUST say which ("Run selection" or "Run"). `;` inside strings (also `$$…$$`), quoted identifiers and comments MUST NOT split a statement. With the cursor in a comment line or in the indent before a statement, that statement MUST run. When there is no statement, the console MUST say so.

### QC-1: Running and Results
- FR-6: While a query runs, the console MUST show elapsed time and a "Cancel" button. Cancel MUST abort the request and MUST say only what is known: that Calma stopped waiting and that the database stops the query at the timeout at the latest.
- FR-7: The draft SQL, selected connector and row limit MUST survive switching tabs and reloading the page, stored per user. Signing out MUST remove them, also in other open tabs. Each connector has its own draft; choosing a connector without one starts from the current text. Changing the connector MUST cancel a running query and clear the result, so a result is never shown under another connector.
- FR-8: An error MUST stay next to the editor with the server's `code` and `message`. When the message contains a line and column, the editor MUST mark that position, corrected for leading whitespace and for the offset of the selection or statement. When it does not, no position MUST be marked. A new run or an edit MUST remove the earlier mark. Recognised formats are `at Line: n, Column: m` (parser) and `(line n, col m)` (ClickHouse).
- FR-9: The row limit MUST be visible on the run control (default 1,000; choices 100, 1,000, 10,000, 50,000). A truncated result MUST say how many rows are shown and that more exist. When fewer rows than chosen arrive, it MUST say that a server limit cut the result. The timeout MUST move to an "Options" menu (choices 5, 10, 30 and 60 s, default 30 s) that says the server may enforce a lower one.
- FR-10: The result table MUST show 100 rows per page, keep the header visible, and allow sorting the loaded rows by one column. When the result is truncated, the sort MUST be labelled as covering loaded rows only. Clicking a cell MUST show its full value with a copy action.
- FR-11: The user MUST be able to download the loaded rows as CSV (RFC 4180, UTF-8) and copy them as tab-separated text. Text cells that start with `=`, `+`, `-`, `@`, tab or carriage return MUST be prefixed with `'`. Numbers MUST NOT be changed, including integers beyond 2^53. For a truncated result the console MUST say that both contain only the loaded rows.
- FR-12: The result area MUST have distinct states for not yet run (with an example query while the editor is empty), running, zero rows, error, cancelled and truncated.

### QC-2: History
- FR-13: Every call to `POST /api/v1/query/execute` by an authenticated writer for an existing connector MUST create one history entry: user, connector, SQL text, status (`success`, `failed`, `rejected`, `abandoned`), error code, duration, row count, truncated and start time. Result rows MUST NOT be stored.
- FR-14: A failed history write MUST be logged and MUST NOT fail or delay the query response.
- FR-15: A "History" panel MUST list entries newest first, filterable by connector and status. Choosing one MUST load its SQL into the editor without running it and without silently discarding an unsaved draft.
- FR-16: History MUST be removed according to OD-2 and MUST be visible according to OD-3.

### QC-2: Saved Queries
- FR-17: Writers MUST be able to save the editor SQL with a required name, an optional description and its connector, then open, update, rename and delete it (`Ctrl/Cmd+S` saves).
- FR-18: An update MUST carry the version the user loaded and MUST be refused with `409` when it changed meanwhile.
- FR-19: Creating, updating and deleting a saved query MUST write an audit event without the SQL text. Deleting a connector MUST keep its saved queries and history, marked as having no connector.

---

## Non-Functional Requirements

- NFR-1: **Safety:** No new path may execute SQL. Saved and history SQL MUST run only through `POST /api/v1/query/execute`, so the guard and the current user's role apply at run time.
- NFR-2: **Database load:** After Cancel or a closed tab, the source MUST have stopped the query within `timeoutMs + 2000 ms`, measured against real PostgreSQL and ClickHouse containers.
- NFR-3: **Bundle:** The editor MUST be loaded only when the console is opened. The initial JavaScript MUST grow by `< 20 KB` gzip and the editor chunk MUST be `< 200 KB` gzip.
- NFR-4: **Responsiveness:** With a 50,000-row, 10-column result, changing page or sort MUST take `< 500 ms` in Chromium, and typing MUST stay `< 100 ms` per keystroke.
- NFR-5: **Accessibility:** Every action MUST work with the keyboard. Focus MUST be able to leave the editor (WCAG 2.1.2), and the console MUST show how. Status MUST NOT be carried by colour alone.
- NFR-6: **Privacy:** SQL text MUST NOT appear in server logs or audit details.
- NFR-7: **Catalog size:** With 500 tables and 5,000 columns, opening the schema browser MUST take `< 500 ms`.

---

## Acceptance Criteria

### AC-1: Editor and Schema Browser (FR-1, FR-2, FR-3, NFR-7)
- **Given** an editor and a connector with a queryable table `orders` and a non-queryable table `salaries`
- **When** the editor opens the console and clicks `orders`, then `salaries`
- **Then** `"orders"` is inserted at the cursor, no query request is sent, and `salaries` is shown as not available and inserts nothing.

### AC-2: Autocomplete With Alias (FR-4)
- **Given** the text `SELECT o. FROM orders o` with the cursor after `o.`
- **When** completion opens
- **Then** the columns of `orders` are offered.

### AC-3: Run Selection and Statement (FR-5)
- **Given** the text `SELECT 1; SELECT ';' AS s -- ; end`
- **When** the cursor is in the second statement and the user presses `Ctrl+Enter`
- **Then** the request SQL is only the second statement; with `SELECT 1` selected, the request SQL is `SELECT 1`.

### AC-4: Cancel (FR-6, FR-12, NFR-2)
- **Given** a query that sleeps longer than its timeout
- **When** the user clicks "Cancel" after one second
- **Then** the result area shows the cancelled state at once, and the source database no longer runs the query within `timeoutMs + 2000 ms`.

### AC-5: Draft Survives (FR-7)
- **Given** typed SQL that was never run
- **When** the user opens the "Connectors" tab, returns, then reloads the page
- **Then** the same SQL, connector and row limit are shown; after sign out and sign in they are not.

### AC-6: Error Position (FR-8)
- **Given** a selection that starts on line 3 and contains a syntax error on its own line 2
- **When** it is run
- **Then** line 4 is marked and the server message is shown unchanged.

### AC-7: Limits, Pages and Sorting (FR-9, FR-10, FR-12, NFR-4)
- **Given** a server started with `CALMA_QUERY_MAX_ROWS=50000` and `CALMA_QUERY_MAX_BYTES=20971520`, a source with 60,000 rows and a row limit of 50,000
- **When** the query runs
- **Then** the console says it shows the first 50,000 rows, 100 rows are in the DOM, sorting is labelled "loaded rows only", and page and sort changes are under 500 ms.

### AC-8: Safe Export (FR-11)
- **Given** a result with the text `=1+1`, a value with a comma, quote and newline, a `NULL` and the number `-5`
- **When** the user downloads CSV
- **Then** the text is `'=1+1`, the second value is quoted per RFC 4180, `NULL` is an empty field and the number is `-5`.

### AC-9: Keyboard and Loading (NFR-3, NFR-5)
- **Given** a signed-in editor on the "Dashboards" tab
- **When** they open the console and use only the keyboard
- **Then** the editor chunk is requested only now, they can run a query and move focus out of the editor, and the bundle budget is met.

### AC-10: History Is Recorded (FR-13, FR-14, FR-15, NFR-6)
- **Given** one successful, one guard-rejected and one failing query
- **When** the user opens "History"
- **Then** three entries show the right status without any result rows, choosing one loads its SQL without running it, and no SQL text is in the logs.

### AC-11: History Access and Retention (FR-16)
- **Given** editor A and editor B with entries, some older than the limit
- **When** each lists history and cleanup runs
- **Then** A does not see B's entries (also by ID), an admin sees both, a viewer gets `403`, and old entries are gone.

### AC-12: Saved Queries (FR-17, FR-18, FR-19, NFR-1)
- **Given** a query saved by editor A
- **When** editor B opens and runs it, then tries to delete it, and A saves over a newer version
- **Then** the run goes through `/query/execute` under B's role, the delete gets `403`, the stale save gets `409`, and audit events hold no SQL text.

---

## Edge Cases

- EC-1: The connector is disconnected or deleted while its draft is open → keep the SQL, ask to choose another connector, run nothing. When the chosen connector already has a draft, the kept SQL is added below it.
- EC-2: The connector has no discovered tables → the schema browser says how to run "Test & discover"; the editor still works.
- EC-3: A table or column name has spaces, quotes or non-ASCII characters → it is quoted and escaped (FR-2).
- EC-4: Two columns share a name → the grid and CSV keep both, by position.
- EC-5: `localStorage` is full or blocked → the console works and says the draft will not be kept.
- EC-6: The session expires during a run → the draft is kept and the sign-in screen is shown. When BI Studio has uncommitted changes, the page stays open and asks to sign in in another tab, because those changes live only in memory.
- EC-7: The network drops during a run → an error state with "Run again"; no automatic retry.
- EC-8: The client disconnects before the server finishes (QC-2) → the entry is `abandoned`, not `success`.
- EC-9: The response exceeds the byte cap → the server returns `BYTE_LIMIT_EXCEEDED` with no rows; the console MUST suggest fewer columns or a smaller row limit.
- EC-10: The server restarts during a run → the request fails and the draft is kept.
- EC-11: An integer is beyond 2^53 → the API sends it as a string, and the grid, sort and CSV use its exact digits.

---

## API Contracts

QC-1 adds no endpoint. It changes one detail of `QueryExecuteResponse`, dataset previews and chart data: integers beyond ±(2^53 − 1) are JSON strings, because a browser would round them. QC-2 adds these, all under `guard_writer` with `require_role` in each handler.

```ts
interface QueryHistoryEntry {
  id: string;
  userId: string;
  connectorId: string | null;
  sql: string;
  status: "success" | "failed" | "rejected" | "abandoned";
  errorCode: string | null;
  elapsedMs: number;
  rowCount: number | null;
  truncated: boolean;
  startedAt: string; // RFC 3339
}
// GET /api/v1/query/history?connectorId=&status=&cursor=&limit=50
interface QueryHistoryPage { items: QueryHistoryEntry[]; nextCursor: string | null }

interface SavedQuery {
  id: string;
  name: string;            // 1..120 characters
  description: string;     // 0..2000 characters
  connectorId: string | null;
  sql: string;             // 1..100000 characters
  ownerId: string;
  version: number;
  createdAt: string;
  updatedAt: string;
}
// GET    /api/v1/saved-queries            -> SavedQuery[]
// POST   /api/v1/saved-queries            -> 201 SavedQuery
// PUT    /api/v1/saved-queries/{id}       (body carries version) -> SavedQuery
// DELETE /api/v1/saved-queries/{id}       -> 204

interface ErrorBody { error: { code: string; message: string; details?: unknown } }
// 400 validation, 401, 403 role or owner, 404, 409 stale version or duplicate name
```

The error body MUST match the existing API error shape.

---

## Data Models

Migration `0008_spec04_query_console.sql`. Existing migrations are not changed.

### `query_history`

| Field | Type | Constraints |
|---|---|---|
| `id` | TEXT | primary key |
| `user_id` | TEXT | not null, references `users` |
| `connector_id` | TEXT | nullable, references `connectors`, `ON DELETE SET NULL` |
| `sql` | TEXT | not null |
| `status` | TEXT | check in the four statuses |
| `error_code` | TEXT | nullable |
| `elapsed_ms` | INTEGER | not null |
| `row_count` | INTEGER | nullable |
| `truncated` | INTEGER | not null, 0 or 1 |
| `started_at` | TEXT | not null; index on `(user_id, started_at)` |

### `saved_queries`

| Field | Type | Constraints |
|---|---|---|
| `id` | TEXT | primary key |
| `name` | TEXT | not null, unique |
| `description` | TEXT | not null, default empty |
| `connector_id` | TEXT | references `connectors`, `ON DELETE SET NULL` |
| `sql` | TEXT | not null |
| `owner_id` | TEXT | not null, references `users` |
| `version` | INTEGER | not null, starts at 1 |
| `created_at` | TEXT | not null |
| `updated_at` | TEXT | not null |

---

## Out of Scope

- OS-1: Query parameters (`{{var}}`), snippets and templating — needs its own injection design.
- OS-2: Creating a chart or dataset from a result — separate flow in BI Studio.
- OS-3: Multiple editor tabs — one draft per connector is enough until users ask.
- OS-4: SQL formatting — Redash shows it can break operators; needs per-dialect tests first.
- OS-5: AI assistance, cost estimate and column statistics — need backend support and data leaving the server.
- OS-6: Server-side cancel by query ID — FR-6 plus the existing timeout bounds the load; revisit if NFR-2 fails.
- OS-7: Exporting more rows than were loaded, and XLSX.
- OS-8: Versioning and publishing saved queries (OD-4).
- OS-9: A console for viewers.

---

## Risks and Unverified Points

- **Corrected 2027-01-01, checked in code:** the server defaults are 10,000 rows (`CALMA_QUERY_MAX_ROWS`), 5 MiB (`CALMA_QUERY_MAX_BYTES`) and 30 s (`CALMA_QUERY_TIMEOUT_MS`). Larger choices are cut to these unless an operator raises them. Only the row cap truncates; the byte cap is an error. The first draft of FR-9, AC-7 and EC-9 was wrong about this.
- Whether a closed request stops the query before its timeout is **not verified**. NFR-2 only requires the timeout bound.
- Parser errors carry `at Line: n, Column: m` (`sqlparser` 0.63.0). ClickHouse 24.8 syntax errors carry `(line n, col m)`, checked by the container test. The formats of PostgreSQL and DataFusion engine errors are **not verified**; test them before claiming a position.
- That 50,000 DOM rows are slow is a **hypothesis**; measure the current console before and after.
- The 150 KB editor size comes from a local esbuild measurement, not from this app's Vite build.
- Ease of use was not tested with real users.

## Verification Plan

`cargo fmt`, `clippy`, `cargo test`, web unit tests (statement splitting, identifier quoting, error offset, CSV escaping) and Playwright for AC-1 to AC-12. AC-4 runs in the container test job. NFR-3 and NFR-4 results are recorded in the pull request.
