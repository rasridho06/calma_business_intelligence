# Apache Superset SQL Lab and Redash query editor: usability research

Accessed 2026-12-27. Versions: latest Superset GitHub release 6.1.0 (2026-05-13) ([releases](https://github.com/apache/superset/releases)); latest Redash release v26.9.0 (2026-09-24) ([releases](https://github.com/getredash/redash/releases)). Source-code findings come from each repo's `master` branch, which can be ahead of the released version. No live instance of either tool was run.

## What does each tool offer, feature by feature?

### Takeaway
Redash is a small single-query editor (schema pane, editor, results/visualization tabs) with strong parameterization. SQL Lab is closer to an IDE (multi-tab, history, table preview, CTAS, dataset/chart hand-off, per-database permission flags), with more to configure.

### Cited Findings

**Layout: Redash**
- Schema browser on the left, hidden with Alt/Option+D or by double-clicking the pane handle. It lists tables, expands to columns, inserts an item into the query, has a search box and a manual refresh (it also refreshes in the background). Not every data source type supports schema loading — [Redash docs: writing queries](https://redash.io/help/user-guide/querying/writing-queries/)
- Page structure: left nav with data source selector and schema browser; resizable vertical split with editor on top; below it parameter widgets, execution status, log lines, then visualization tabs; a footer with execution metadata. One query per page, no in-app editor tabs in this component — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)
- Last selected data source is remembered in localStorage — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)

**Layout: Superset**
- SQL Lab components include a left bar (database/schema/table tree), tabbed editors, table preview, a south pane with results and query history, a status bar, limit selector, cost estimate button, template params editor, save query, save dataset, schedule, share — [SqlLab/components](https://github.com/apache/superset/tree/master/superset-frontend/src/SqlLab/components)
- Initial editor (north pane) height is 30%; editor font size is adjustable 8–32, default 12 — [SqlLab/constants.ts](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts)
- Editor tabs are persisted server-side by default (`SQLLAB_BACKEND_PERSISTENCE: True`) and autosaved — [config.py](https://github.com/apache/superset/blob/master/superset/config.py), [issue #46016](https://github.com/apache/superset/issues/46016)

**Autocomplete**
- Redash: live autocomplete on by default; suggests tables, columns, SQL keywords and query snippet titles; toggled with a lightning-bolt icon; Ctrl+Space triggers it manually; live mode is auto-disabled above 5,000 schema tokens — [Redash docs](https://redash.io/help/user-guide/querying/writing-queries/). The toggle is stored per browser (`liveAutocomplete`, default true) — [useAutocompleteFlags.js](https://github.com/getredash/redash/blob/master/client/app/pages/queries/hooks/useAutocompleteFlags.js)
- Superset: ranked suggestions (keywords 100, functions 90, schemas 60, tables 55, columns 50), each labelled with its kind; column suggestions come from table metadata already cached in the session — [useKeywords.ts](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/EditorWrapper/useKeywords.ts), [constants.ts](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts). The editor menu has an "Autocomplete" toggle — [SqlEditor/index.tsx](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/SqlEditor/index.tsx)

**Table preview**
- Superset: selecting a table shows its schema and runs a sample query; preview limit is 100 rows — [constants.ts](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts), [discussion #24115](https://github.com/apache/superset/discussions/24115)
- Redash: the schema browser shows table and column names; the docs page describes no row preview — [Redash docs](https://redash.io/help/user-guide/querying/writing-queries/)

**Running selected text / multiple statements**
- Redash: with text selected (more than 1 character) the button reads "Execute Selected" and only the selection runs — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx), [QueryEditor/index.jsx](https://github.com/getredash/redash/blob/master/client/app/components/queries/QueryEditor/index.jsx)
- Superset: the button reads "Run selection" when text is selected, "Run" otherwise, and turns into "Stop" while running — [RunQueryActionButton](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/RunQueryActionButton/index.tsx). There is also "Run current query" on Ctrl+Shift+Enter — [KeyboardShortcutButton](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/KeyboardShortcutButton/index.tsx)
- Superset: with several statements run together, all execute but only the last result is shown — [discussion #43067](https://github.com/apache/superset/discussions/43067)

**Cancel and async**
- Redash: runs are jobs with states "Query in queue...", "Executing query...", "Loading results...", with an elapsed timer and a Cancel button (showing "Cancelling...") — [QueryExecutionStatus.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/components/QueryExecutionStatus.jsx)
- Superset: synchronous by default; async through Celery is a per-database setting (`allow_run_async`, default False) or forced with `SQLLAB_FORCE_RUN_ASYNC` (default False) — [models/core.py](https://github.com/apache/superset/blob/master/superset/models/core.py), [config.py](https://github.com/apache/superset/blob/master/superset/config.py)
- Superset: Stop is recorded first, then engine cancellation is best-effort; if the engine rejects it the statement may run to completion but results are discarded, and the UI still says "Query was stopped." — [docs: exploring data](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx)

**Row limits**
- Redash: "LIMIT 1000" checkbox ("Auto limit results to first 1000 rows"), disabled with a tooltip for data sources that do not support it — [AutoLimitCheckbox.jsx](https://github.com/getredash/redash/blob/master/client/app/components/queries/QueryEditor/AutoLimitCheckbox.jsx). New queries have it on unless the user last turned it off (`applyAutoLimit`, default true) — [services/query.js](https://github.com/getredash/redash/blob/master/client/app/services/query.js). The server appends ` LIMIT 1000` only to SELECTs with no existing LIMIT/OFFSET — [query_runner/__init__.py](https://github.com/getredash/redash/blob/master/redash/query_runner/__init__.py)
- Superset: a "Limit" dropdown in powers of ten up to `SQL_MAX_ROW` — [QueryLimitSelect](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/QueryLimitSelect/index.tsx); the server fetches one extra row to detect truncation and caps at `SQL_MAX_ROW`, and does not limit mutating statements — [sql_lab.py](https://github.com/apache/superset/blob/master/superset/sql_lab.py). The UI states why rows are limited (e.g. "The number of rows displayed is limited to N by the dropdown.") — [ResultSet](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/ResultSet/index.tsx)

**Results grid**
- Superset: has a "Filter results" box, rows-returned count, "The query returned no data" notice, "Refetch results", and "Fetch data preview" — [ResultSet](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/ResultSet/index.tsx); an optional "Render HTML" toggle — [SqlEditor](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/SqlEditor/index.tsx)
- Redash: results appear as tabs of visualizations (table first) plus "Refresh Now" — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)

**Query history and saved queries**
- Superset: a paginated Query History tab (empty state "Run a query to display query history") — [QueryHistory](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/QueryHistory/index.tsx); saved queries and a share action — [SqlLab/components](https://github.com/apache/superset/tree/master/superset-frontend/src/SqlLab/components). `QUERY_SEARCH_LIMIT = 1000` — [config.py](https://github.com/apache/superset/blob/master/superset/config.py)
- Redash: a new query is an unpublished draft named "New Query"; renaming or clicking Publish publishes it; drafts cannot be added to dashboards or used by alerts — [Redash docs](https://redash.io/help/user-guide/querying/writing-queries/). Save button shows "*" when there are unsaved changes — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx). Version history is still an open request (27 reactions, opened 2013) — [issue #25](https://github.com/getredash/redash/issues/25)

**Chart / dataset from results**
- Superset: results can be saved as a dataset ("Save & Explore" / "Overwrite & Explore"); SQL Lab queries must first be saved as datasets before charting — [ResultSet](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/ResultSet/index.tsx), [docs](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx). "CREATE TABLE AS" / "CREATE VIEW AS" appear when the database allows CTAS/CVAS (both default off); scheduling requires a successful run first — [SqlEditor](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/SqlEditor/index.tsx), [models/core.py](https://github.com/apache/superset/blob/master/superset/models/core.py)
- Redash: add visualizations directly as tabs on the same page; "Add to Dashboard" and "Embed Elsewhere" in a menu — [QueryControlDropdown.jsx](https://github.com/getredash/redash/blob/master/client/app/components/EditVisualizationButton/QueryControlDropdown.jsx), [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)

**Export**
- Redash: CSV, TSV, Excel downloads — [QueryControlDropdown.jsx](https://github.com/getredash/redash/blob/master/client/app/components/EditVisualizationButton/QueryControlDropdown.jsx)
- Superset: "Download to CSV" and "Copy to Clipboard", disabled without the export permission; a dialog warns that the download follows the LIMIT ("adjust the LIMIT" for the full set) — [ResultSet](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/ResultSet/index.tsx). CSV encoding is utf-8-sig; streaming threshold 100,000 rows — [config.py](https://github.com/apache/superset/blob/master/superset/config.py)

**Templating and parameters**
- Redash: `{{ name }}` creates a widget above results. Types: Text, Number, Date, Date and Time (with/without seconds), Date Range (`{{ x.start }}`/`{{ x.end }}`), Dropdown List, Query Based Dropdown, multi-select. URL form `?p_name=value`. Dynamic dates such as "Last 7 days" are computed in the browser and do not work with scheduled queries — [Redash docs: parameters](https://redash.io/help/user-guide/querying/query-parameters/). "Add New Parameter" is Cmd/Ctrl+P — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)
- Superset: Jinja (`{{ }}`, `{% %}`), with parameters defined as JSON in a "Parameters" menu; requires `ENABLE_TEMPLATE_PROCESSING` (default False) — [docs: SQL templating](https://github.com/apache/superset/blob/master/docs/docs/using-superset/sql-templating.mdx), [config.py](https://github.com/apache/superset/blob/master/superset/config.py)

**Keyboard shortcuts**
- Redash: execute Ctrl/Cmd+Enter (also Alt+Enter, Ctrl+Enter, Shift+Enter); save Ctrl/Cmd+S; format Ctrl/Cmd+Shift+F (only for supported syntaxes); new parameter Ctrl/Cmd+P; autocomplete Ctrl+Space; schema browser Alt+D or Alt+Shift+D; Esc leaves the editor; button tooltips show the shortcut — [QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx), [QueryEditorControls.jsx](https://github.com/getredash/redash/blob/master/client/app/components/queries/QueryEditor/QueryEditorControls.jsx), [docs](https://redash.io/help/user-guide/querying/writing-queries/)
- Superset: run Ctrl+R / Ctrl+Enter / Alt+Enter; run current query Ctrl+Shift+Enter; stop Ctrl+X (mac) / Ctrl+E (others); new tab Ctrl+Q (Windows) / Ctrl+T (others); format Ctrl+Shift+F; previous/next tab Ctrl+[ / Ctrl+]; find Ctrl/Cmd+F. An in-app "Keyboard shortcuts" modal lists them — [KeyboardShortcutButton](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/KeyboardShortcutButton/index.tsx)

**Error display**
- Redash: inline alert above results, "Error running query: <engine message>" — [QueryExecutionStatus.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/components/QueryExecutionStatus.jsx)
- Superset: "Database error" blocks in the results pane, de-duplicated, with a "Retry fetching results" action for some errors — [ResultSet](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/ResultSet/index.tsx). Optional query validators per engine, with a 10 s validation timeout — [config.py](https://github.com/apache/superset/blob/master/superset/config.py)

**Permissions and read-only safety**
- Redash: per data source, a group gets "Full access" (view and run new queries) or "View Only" (view existing) — [Redash docs: permissions](https://redash.io/help/user-guide/users/permissions-groups/). View-only users can run a saved parameterized query only if its parameters are safe; Text parameters are "unsafe" and are blocked for view-only users, embeds and shared dashboards — [handlers/query_results.py](https://github.com/getredash/redash/blob/master/redash/handlers/query_results.py), [docs](https://redash.io/help/user-guide/querying/query-parameters/)
- Superset: SQL Lab needs the `sql_lab` role (Alpha/Gamma do not include it) — [security docs](https://github.com/apache/superset/blob/master/docs/admin_docs/security/security.mdx). Per database: `expose_in_sqllab` (default True), `allow_dml` (default False), `allow_ctas` (default False) — [models/core.py](https://github.com/apache/superset/blob/master/superset/models/core.py). Mutations are rejected by parsing the SQL when `allow_dml` is off; some file-I/O statements are rejected regardless — [sql_lab.py](https://github.com/apache/superset/blob/master/superset/sql_lab.py)
- Superset: `DISALLOWED_SQL_FUNCTIONS`/`DISALLOWED_SQL_TABLES` are safeguards, and the security docs recommend a least-privilege, typically read-only, database account. Row-level security applies in SQL Lab only with `RLS_IN_SQLLAB` (default False) — [security docs](https://github.com/apache/superset/blob/master/docs/admin_docs/security/security.mdx), [config.py](https://github.com/apache/superset/blob/master/superset/config.py)

### Inferences
- A reasonable minimum set for a small console, taken from what both tools share: searchable schema pane with click-to-insert, run or run-selection on Ctrl/Cmd+Enter, elapsed timer with cancel, visible default row limit with a truncation notice, inline engine error, CSV export, saved queries.
- SQL text parsing is not enough as the only read-only guard. Superset itself recommends a read-only DB account, so a new console should use one and treat parsing as a second layer for clearer errors.
- Superset's CTAS, Jinja, async workers and validators add configuration and infrastructure that a small self-hosted app can defer. Redash-style typed `{{param}}` widgets are a smaller step than Jinja.

### Gaps
- Exact behaviour of Superset's results grid (sorting, column resize, virtualized rendering) was not verified.
- Superset's schema-tree behaviour and its error-position highlighting in the editor were not verified; neither was any line/column error marker in Redash.
- Redash's table-view page size and browser rendering limit were not checked.
- Redash keyboard shortcut for adding a visualization etc. appears only in a ~10-year-old [forum thread](https://discuss.redash.io/t/shortcuts-for-redash/1796); not treated as current.

## Which workflows are these tools praised and criticised for?

### Takeaway
Reviewers see Redash as immediately usable for anyone who knows SQL, and SQL Lab as more powerful but with a learning curve. Recurring complaints are around lost or hidden state, unreliable cancel, costly auto-actions, shortcut conflicts and missing query versioning.

### Cited Findings

**Praise (third-party comparison blogs, lower reliability; some vendor-authored)**
- Redash's editor is described as immediately obvious to SQL-client users, while SQL Lab takes about 30 minutes of exploration and is closer to a full IDE — [fastero.com comparison](https://fastero.com/blog/superset-vs-redash-open-source-sql-dashboards-compared) (vendor of a competing product)
- Another comparison covers both plus Metabase — [meetrix.io](https://meetrix.io/blogs/metabase-vs-redash-vs-superset/)
- One source calls Superset's editor functional but barebones with no useful autocomplete (seen in search summary of the same result set; conflicts with the autocomplete code cited above) — [listicler.com](https://listicler.com/comparisons/redash-vs-apache-superset)

**Superset criticisms (GitHub)**
- Shortcuts override standard browser/text-editing shortcuts (closed, 2020) — [issue #9990](https://github.com/apache/superset/issues/9990)
- Multiple statements return only the last result (2026-08) — [discussion #43067](https://github.com/apache/superset/discussions/43067)
- Selecting a table triggers 6–7 backend requests plus queries for the preview; "Select all" tables could lock browser and database with thousands of tables (2023) — [discussion #24115](https://github.com/apache/superset/discussions/24115)
- Edits typed while the tab autosave is in flight are lost on reload (2026-11, closed) — [issue #46016](https://github.com/apache/superset/issues/46016)
- Trino queries kept running after Stop (2023, closed) — [issue #24858](https://github.com/apache/superset/issues/24858)
- CTAS/CVAS silently ignore row limits (open, 2026-12-24) — [issue #48557](https://github.com/apache/superset/issues/48557)
- No warning before expensive queries; proposal for an estimate button (2026-04). Note cost estimation already exists for some engines behind `ESTIMATE_QUERY_COST` (default False) — [discussion #39650](https://github.com/apache/superset/discussions/39650), [config.py](https://github.com/apache/superset/blob/master/superset/config.py)
- Schema browser sorts names case-sensitively — [issue #46316](https://github.com/apache/superset/issues/46316)
- Executing an empty or comment-only query returned HTTP 500 (2026-12, closed) — [issue #47158](https://github.com/apache/superset/issues/47158)
- Database/schema/table selection UI was reworked via a proposal (SIP-111) — [issue #26395](https://github.com/apache/superset/issues/26395)
- Long-standing requests (now closed): direct CSV export, copy results to paste into spreadsheets, realtime syntax validation, fewer steps from query to chart — [#10331](https://github.com/apache/superset/issues/10331), [#10332](https://github.com/apache/superset/issues/10332), [#6707](https://github.com/apache/superset/issues/6707), [#6681](https://github.com/apache/superset/issues/6681)

**Redash criticisms**
- Optional parameters are not supported; users add workarounds in SQL (open, 102 reactions) — [issue #3011](https://github.com/getredash/redash/issues/3011)
- No query versioning (open, 27 reactions) — [issue #25](https://github.com/getredash/redash/issues/25)
- Cannot delete a query (open, 36 reactions; title as listed, current behaviour not verified) — [issue #1008](https://github.com/getredash/redash/issues/1008)
- Permissions model considered inadequate (open, 47 reactions) — [issue #3284](https://github.com/getredash/redash/issues/3284)
- Non-admins want to cancel their queries, which are often not cancelled when the browser closes (open, 2018; old, may be partly outdated given the Cancel button in current code) — [issue #2862](https://github.com/getredash/redash/issues/2862)
- Format query breaks the Postgres JSON operator (open) — [issue #5644](https://github.com/getredash/redash/issues/5644)
- Editor pane collapsed/open state not remembered (open) — [issue #2479](https://github.com/getredash/redash/issues/2479)
- MySQL runner has no read timeout, so a dropped connection can hang queries forever (open, 2026-09) — [issue #7804](https://github.com/getredash/redash/issues/7804)
- Autocomplete improvement requests remain open — [#3067](https://github.com/getredash/redash/issues/3067), [#2329](https://github.com/getredash/redash/issues/2329)
- Third-party reviews cite slowed development after the 2020 Databricks acquisition and hosted-service shutdown in 2021 — [modern-datatools.com](https://www.modern-datatools.com/tools/redash). The "one release a year" claim sits awkwardly with two releases in 2026 (v26.3.0, v26.9.0) — [releases](https://github.com/getredash/redash/releases)

### Inferences
- Design lessons: never silently drop results or edits; make Stop honest about whether the engine actually cancelled; do not auto-run queries on table click without bounds; avoid overriding browser shortcuts; label which limit truncated the result.
- With multiple statements, either show a result per statement or reject/warn, rather than silently showing only the last one.

### Gaps
- No current user survey or systematic usability study of either editor was found.
- Reddit/Hacker News threads were not reviewed. Issue searches were keyword-based and not exhaustive; closed status was not checked for whether it was fixed or closed as stale.

## What are the exact default behaviours and limits?

### Takeaway
Superset: 1,000-row default, 100,000 hard cap, 10,000 displayed, 30 s sync timeout, 6 h async, DML off. Redash: 1,000-row auto-limit on by default, no query time limit by default.

### Cited Findings

**Superset** ([config.py](https://github.com/apache/superset/blob/master/superset/config.py) unless noted)
- `DEFAULT_SQLLAB_LIMIT = 1000`
- `SQL_MAX_ROW = 100000`
- `DISPLAY_MAX_ROW = 10000` (browser display only; comment says it does not affect exported CSVs)
- `SQLLAB_TIMEOUT` = 30 s (synchronous); `SQLLAB_ASYNC_TIME_LIMIT_SEC` = 6 h
- `SUPERSET_WEBSERVER_TIMEOUT` = 1 min
- `SQLLAB_VALIDATION_TIMEOUT` = 10 s; `SQLLAB_QUERY_COST_ESTIMATE_TIMEOUT` = 10 s; `SQLLAB_QUERY_RESULT_TIMEOUT = 0` (none)
- `SQL_MAX_PARSE_LENGTH = 1_000_000` characters/bytes (docs say 1 MB)
- `QUERY_SEARCH_LIMIT = 1000`
- `RESULTS_BACKEND = None`
- `CSV_STREAMING_ROW_THRESHOLD = 100000`
- Feature flags: `ENABLE_TEMPLATE_PROCESSING` False, `ESTIMATE_QUERY_COST` False, `GLOBAL_ASYNC_QUERIES` False, `RLS_IN_SQLLAB` False, `SQLLAB_BACKEND_PERSISTENCE` True, `SQLLAB_FORCE_RUN_ASYNC` False, `ALLOW_FULL_CSV_EXPORT` False
- Table preview 100 rows; editor SQL state debounce 2,000 ms; validation debounce 600 ms; localStorage result cap 1 MB, total 5 MB, max age 24 h — [constants.ts](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts)
- Database defaults: `expose_in_sqllab` True; `allow_run_async`, `allow_ctas`, `allow_dml`, `allow_file_upload` False — [models/core.py](https://github.com/apache/superset/blob/master/superset/models/core.py)

**Redash** ([settings/__init__.py](https://github.com/getredash/redash/blob/master/redash/settings/__init__.py) unless noted)
- Auto limit 1,000 rows, on by default — [services/query.js](https://github.com/getredash/redash/blob/master/client/app/services/query.js), [query_runner](https://github.com/getredash/redash/blob/master/redash/query_runner/__init__.py)
- `ADHOC_QUERY_TIME_LIMIT = -1` and `SCHEDULED_QUERY_TIME_LIMIT = -1` (no limit)
- Unused query results cleanup enabled: 100 per run, max age 7 days
- Schema refresh every 30 (minutes per the env setting), timeout 300 s
- `ALLOW_PARAMETERS_IN_EMBEDS` False
- Live autocomplete disabled above 5,000 schema tokens — [docs](https://redash.io/help/user-guide/querying/writing-queries/)

### Inferences
- For a small self-hosted console, sensible starting values matching common practice: default 1,000 rows, a hard server cap, and a finite query timeout (Redash's unlimited default combined with issue #7804 shows the risk of having none).

### Gaps
- Superset query-history retention/pruning default was not determined.
- Redash's maximum result size/row cap when auto-limit is unchecked: none found in the settings grep; not proven absent.
- Values are from `master`; they were not diffed against the 6.1.0 or v26.9.0 release tags.
