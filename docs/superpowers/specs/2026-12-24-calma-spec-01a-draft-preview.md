# Calma Spec 01A — Draft Preview & Column Pickers

- **Author:** rasridho06 (with Claude)
- **Date:** 2026-12-24
- **Status:** Draft (implementation MUST NOT start before the owner approves)
- **Reviewers:** rasridho06 (pending)
- **Amends:** `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (`FR-14`, `FR-16`)
- **Evidence:** `docs/research/research_notes/Calma product direction 2027/feature_design.md` ("Draft preview")

---

## Context

An editor can only preview a dataset or chart after committing it. `POST /api/v1/datasets/{id}/preview` and `POST /api/v1/charts/{id}/data` load definitions with `get_head_asset` (`calma/crates/calma-api/src/routes/workspace.rs`), and BI Studio disables both preview buttons until the asset exists in the last commit (`calma/web/src/BiStudioPanel.tsx:1133`, `:1530`). After a later edit, the button works again but shows the committed version, not the text on screen. Every experiment therefore costs a commit and adds noise to the version history. No external demand data was found for this change; it is justified as a gap in the product's own core workflow.

The parts needed already exist. `execute_compiled_chart` takes the dataset, metrics, and chart as arguments, so it does not depend on HEAD. `compile_chart_query` and `sqlguard::guard` check the SQL they are given on every execution. Metabase and Superset also run unsaved queries from the request body. Superset's CVE-2026-23982 shows the risk to avoid: it authorised a saved object once and then trusted changed SQL. This spec therefore authorises the submitted definition on each request and stores nothing.

Two related problems sit in the same screen. A slow preview response is shown even if the editor has since switched to another asset, because the handlers write whichever response arrives last (`BiStudioPanel.tsx:516`). Column names must also be typed from memory, although the connector catalog and the dataset preview already know them.

This spec is small on purpose: one endpoint, no schema migration, and no new dependency.

---

## Functional Requirements

### Endpoint
- FR-1: `POST /api/v1/preview` MUST execute a dataset or chart definition supplied in the request body and return its rows. The request MUST carry every definition it needs (the dataset, and for a chart also its metrics). The server MUST NOT read definitions from HEAD or from a published commit.
- FR-2: Only `admin` and `editor` MUST be able to call the endpoint. The route MUST be registered in the `guard_writer` group and the handler MUST call `require_role`.
- FR-3: The server MUST apply the same checks as a commit before contacting a data source: `AssetPayload::validate_and_normalize`, `validate_asset_sql_at_commit` (including the `is_queryable` rule and `echartsOptions` check), and execution through the existing read-only engine path. For a chart, every ID in `metricIds` MUST have a supplied metric, and every supplied metric's `datasetId` MUST equal the chart's `datasetId`.
- FR-4: A preview MUST NOT write to any metadata table: no commit, blob, HEAD row, or audit event.
- FR-5: `timeoutMs` MUST default to `10000`. `maxRows` MUST default to `500` for a dataset and to the server cap for a chart, as the existing endpoints do. All caps MUST be clamped with `clamp_query_caps`.

### BI Studio
- FR-6: The preview buttons MUST be enabled for uncommitted assets and MUST preview the definition currently on screen. A preview MUST NOT change the undo history or the uncommitted-change count.
- FR-7: Starting a new preview, or selecting another asset, MUST abort the running request. A response that does not belong to the latest request MUST be ignored.
- FR-8: When the previewed definition changes after the result arrived, the result MUST stay visible and be marked "Outdated: the draft has changed". For a chart, a change to its dataset or to one of its metrics counts as a change.
- FR-9: The chart editor MUST offer the dataset's columns as choices for dimensions and for the time column. Columns MUST come from the latest successful preview of the same dataset SQL and connector, or from a "Load columns" button that previews the dataset with `maxRows: 1`. Calma MUST NOT query the source without a user action. Free text MUST remain possible.
- FR-10: The dataset editor MUST offer the connector's queryable tables. Choosing one MUST insert `SELECT * FROM <schema>.<table>` when the SQL is empty, and the quoted table name at the cursor otherwise. Quoting MUST follow the connector type (backticks for ClickHouse, double quotes otherwise).

---

## Non-Functional Requirements

- NFR-1: **Security:** A preview MUST NOT be able to run any statement, or read any table, that `POST /api/v1/query/execute` rejects for the same user. Error messages MUST pass through the existing sanitising path.
- NFR-2: **Bounded database load:** After a client disconnects or a preview times out, the source database MUST have stopped the query within `timeoutMs + 2000 ms`. This MUST be measured against real PostgreSQL and ClickHouse containers.
- NFR-3: **Overhead:** The server MUST add `< 50 ms` p95 to the query time for a chart with 10 metrics against a local-file source, measured over 100 requests in a release build. The result MUST be recorded in the pull request.
- NFR-4: **Accessibility:** Column and table pickers MUST be usable with the keyboard alone and MUST have accessible names. The "Outdated" mark MUST be text, not only colour.
- NFR-5: **Compatibility:** The two existing endpoints MUST keep their current behaviour.

---

## Acceptance Criteria

### AC-1: Preview an Uncommitted Chart (FR-1, FR-4, FR-5, FR-6)
- **Given** a connected `local_file` source and a workspace with zero commits, where the editor drafted a dataset, one metric, and a chart
- **When** the editor clicks "Preview chart"
- **Then** the chart renders real aggregated rows, and `GET /api/v1/commits` still returns an empty list, the uncommitted-change count and undo count are unchanged, and no row was added to `audit_events`, `workspace_commits`, `asset_blobs`, or any HEAD table (`datasets`, `metrics`, `charts`).

### AC-2: Preview Shows the Edited Draft, Not HEAD (FR-1, FR-6, NFR-5)
- **Given** a committed dataset that returns 3 rows
- **When** the editor adds a `WHERE` clause that leaves 1 row and previews without committing
- **Then** the preview returns 1 row, and `POST /api/v1/datasets/{id}/preview` still returns 3 rows.

### AC-3: Submitted SQL Is Always Guarded (FR-3, NFR-1)
- **Given** an `editor` and a connector with table `secrets` marked `is_queryable = false`
- **When** they send previews whose dataset SQL is `DROP TABLE orders`, `SELECT 1; SELECT 2`, or `SELECT * FROM secrets`, or whose metric `expression` or `filterSql` contains a subquery
- **Then** each response is HTTP `400` with `QUERY_NOT_READ_ONLY` or HTTP `403` with `FORBIDDEN`, matching what a commit of the same definition returns, and the source receives no query.

### AC-4: Role Enforcement (FR-2)
- **Given** a `viewer` session and an unauthenticated client
- **When** each calls `POST /api/v1/preview` with a valid body
- **Then** they receive HTTP `403` and HTTP `401`, and the source receives no query.

### AC-5: Inconsistent Definitions Are Rejected (FR-3)
- **Given** a chart request where one ID in `metricIds` has no supplied metric, and another where a metric's `datasetId` differs from the chart's
- **When** each is sent
- **Then** both return HTTP `400` with `VALIDATION_ERROR` naming the metric ID.

### AC-6: Late Responses Are Ignored (FR-7)
- **Given** a preview of dataset A whose response is delayed by 2 seconds
- **When** the editor selects dataset B and previews it, and B answers first
- **Then** the screen shows B's rows before and after A's response would have arrived, and the request for A was aborted.

### AC-7: Outdated Mark (FR-8)
- **Given** a rendered chart preview
- **When** the editor changes the SQL of the chart's dataset
- **Then** the result stays visible with the text "Outdated: the draft has changed", and undoing the change removes the mark.

### AC-8: Column Pickers (FR-9, NFR-4)
- **Given** a chart whose dataset has columns `city`, `status`, and `amount`, with no preview run yet
- **When** the editor presses "Load columns" and selects `city` and `status` using only the keyboard
- **Then** `dimensionColumns` equals `["city","status"]`, exactly one source query ran, and typing `region` by hand still adds it.

### AC-9: Table Picker (FR-10)
- **Given** an empty dataset on a ClickHouse connector whose catalog holds the queryable table `analytics.my-orders` and one non-queryable table
- **When** the editor chooses `my-orders`
- **Then** the SQL becomes ``SELECT * FROM `analytics`.`my-orders` ``, and the non-queryable table is not listed.

### AC-10: Slow Queries Stop in the Database (FR-5, NFR-2)
- **Given** real PostgreSQL 16 and ClickHouse containers and a read-only query that needs more than 60 seconds
- **When** it is previewed with `timeoutMs: 2000`, and again with the client disconnecting after 500 ms
- **Then** `pg_stat_activity` and `system.processes` show no such query 4 seconds after the start of each request, and the first request returns `QUERY_TIMEOUT`.

### AC-11: Measured Overhead (NFR-3)
- **Given** a release build, a local-file source, and a chart with 10 metrics
- **When** 100 previews run one after another
- **Then** the p95 of total request time minus `elapsedMs` is below 50 ms, and the figure is recorded with its date and commit in the pull request.

---

## Edge Cases

- EC-1: The connector is missing or not `connected` → HTTP `404` or `400`, as in `load_connected_connector`. No partial result.
- EC-2: The dataset returns zero rows → columns are still returned and the pickers work.
- EC-3: The query exceeds the byte cap → `BYTE_LIMIT_EXCEEDED`; the previous result is cleared, and the error is shown.
- EC-4: The chart draft refers to a metric or dataset deleted in the same draft → the client shows which reference is missing and sends no request.
- EC-5: Two result columns have the same name → the picker lists the name once.
- EC-6: A column name contains a comma → the picker MUST store it as one dimension. `CommaListInput` cannot represent it as text, so such a column MUST be shown as a removable choice.
- EC-7: The user's role is lowered while BI Studio is open → HTTP `403` is shown; the draft is kept.

---

## API Contracts

`POST /api/v1/preview` → HTTP `200` with `PreviewResponse`. Errors use the existing `ApiError` envelope: `400 VALIDATION_ERROR`, `400 QUERY_NOT_READ_ONLY`, `401 UNAUTHORIZED`, `403 FORBIDDEN`, `404 NOT_FOUND`, and the existing codes for timeout, byte limit, and upstream failure.

```typescript
// DatasetDef, MetricDef, ChartDef and RuntimeFilterInput are the Spec 01 types.
interface PreviewCaps {
  timeoutMs?: number; // default 10000
  maxRows?: number;
  maxBytes?: number;
}

interface DatasetPreviewDraft extends PreviewCaps {
  kind: "dataset";
  dataset: DatasetDef;
}

interface ChartPreviewDraft extends PreviewCaps {
  kind: "chart";
  dataset: DatasetDef;
  metrics: Record<string, MetricDef>; // keyed by metric ID
  chart: ChartDef;
}

type PreviewRequest = DatasetPreviewDraft | ChartPreviewDraft;

// Same shape as the existing DatasetPreviewResponse.
interface PreviewResponse {
  columns: { name: string; arrowType: string }[];
  rows: unknown[][];
  rowCount: number;
  truncated: boolean;
  elapsedMs: number;
  warnings: string[];
}
```

---

## Data Models

No table, column, or migration is added. The only new state lives in the browser and is lost on reload:

| Field | Type | Constraints |
|---|---|---|
| `requestId` | number | Increases with each preview; only the latest may update the screen |
| `previewedDefinition` | canonical JSON string | Compared with the current draft for the "Outdated" mark |
| `datasetColumns` | map from connector ID + SQL to column names | Filled only by successful previews |

---

## Out of Scope

- OS-1: Previewing a whole draft dashboard with its filters. Chart previews cover the main need; revisit after this ships.
- OS-2: Previewing viewer permissions or a published commit. Viewers only see published content.
- OS-3: Saving, sharing, or caching preview results. It would need storage and access rules.
- OS-4: A server-side limit of one active preview per user. Editors can already run queries through the SQL console under the same caps; add it if `NFR-2` fails or load becomes a problem.
- OS-5: SQL autocompletion. The table picker is enough for now.
- OS-6: Removing the two HEAD-based endpoints. They are public API and are kept (`NFR-5`).
- OS-7: Splitting `BiStudioPanel.tsx` beyond the code this change touches.
