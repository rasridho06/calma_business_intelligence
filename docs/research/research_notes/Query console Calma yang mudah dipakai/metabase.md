# Metabase SQL (native) query editor: usability research (as of 27 Dec 2026)

## What does the editor offer, screen by screen?

### Takeaway
Metabase's SQL editor is a simple single-statement editor with a filter-widget bar above it, a sidebar (data reference, variables, snippets), run-selection, and charting on the same results. Its strongest idea is turning `{{variables}}` into UI widgets so non-SQL users can reuse an analyst's query.

### Cited Findings
**Entry and layout**
- A SQL query is started from **+ New > SQL query** (console icon). A filter widget bar may appear above the editor when the query uses variables. [Docs: SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- The native editor sidebar has three tabs: data reference, SQL variables, snippets. [Glossary](https://www.metabase.com/glossary/native_query_editor)
- Global shortcut `c` then `n` creates a native query. [Keyboard shortcuts](https://www.metabase.com/docs/latest/exploration-and-organization/keyboard-shortcuts)

**Data reference (schema browser)**
- Opened by the book icon in the editor. The panel shows databases, models, tables and fields. Clicking a table or model shows description and columns. Clicking a column shows description and, for low-cardinality columns, sample values. A "Connections" section lists foreign-key relationships. [Data reference](https://www.metabase.com/docs/latest/exploration-and-organization/data-model-reference)
- The docs do not describe click-to-insert of names into the editor; clicking is described as viewing details. [Data reference](https://www.metabase.com/docs/latest/exploration-and-organization/data-model-reference)

**Autocomplete**
- The product page says autocomplete covers keywords, table names, column names and more (seen via search summary). [SQL editor feature page](https://www.metabase.com/features/sql-editor)
- Referencing saved questions/models: type `{{#` plus at least one character of a name or ID; selecting adds the closing `}}`; results are limited to the currently selected database. [Referencing saved questions](https://www.metabase.com/docs/latest/questions/native-editor/referencing-saved-questions-in-queries)
- A community thread states autocomplete queries the app DB and returns 50 results, and mentions `MB_NATIVE_QUERY_AUTOCOMPLETE_MATCH_STYLE=prefix` (older forum source, via search summary, not verified for current versions). [Discourse 25254](https://discourse.metabase.com/t/sql-autocomplete-functionality/25254)

**Run, cancel, format**
- Blue "Run query" button; `Ctrl+Enter` (Win/Linux) or `Cmd+Return` (Mac). Highlighting text runs only the selection. SQL is sent to the database as written. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- A format button (document icon in the editor sidebar) formats SQL; not available for SQLite or SQL Server. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- A commit fixed cancelling a native query by keyboard shortcut (issue 11727), so a cancel shortcut exists; the exact key was not confirmed (search summary only). [commit mirror](https://code.umd.edu/eds/metabase/-/commit/9f9f9f05aefd9c52588dea881b72a0e8f3824a69)

**AI**
- Inline SQL generation/edit in the editor: `Cmd/Ctrl+Shift+I`; Metabot sidebar: `Cmd/Ctrl+E` (search summary of official docs). [Metabot docs](https://www.metabase.com/docs/latest/ai/metabot)
- Metabase 59 (Mar 2026) added prompt-based SQL generation in the editor for open-source self-hosted with a bring-your-own Anthropic key (search summary). [Metabase 59](https://www.metabase.com/releases/metabase-59)

**Variables / filter widgets**
- `{{name}}` creates a variable, each gets its own filter widget; widgets can be drag-reordered. Types: field filter (smart date picker / dropdown bound to a real column), basic text/number/date, time grouping, table. Docs say you almost always want field filters. [SQL parameters](https://www.metabase.com/docs/latest/questions/native-editor/sql-parameters)
- Per-variable settings: widget type, label, input method (dropdown, search box, input box), table/field alias, optional default. Values can be set via URL (`?category=Gizmo&maxprice=50`). [SQL parameters](https://www.metabase.com/docs/latest/questions/native-editor/sql-parameters)
- Variables connect to dashboard filters; basic Date variables only support the "Single Date" dashboard filter. [SQL parameters](https://www.metabase.com/docs/latest/questions/native-editor/sql-parameters)

**Snippets**
- Highlight SQL, right-click, **Save as snippet**, or create from the sidebar; insert as `{{snippet: name}}`. Edits propagate to every question using it (a broken edit breaks them all). Snippets can only be archived, not deleted. Anyone with native access to any database can see, create and edit all snippets; folders and folder permissions are on "some plans". [Snippets](https://www.metabase.com/docs/latest/questions/native-editor/snippets)

**Results and visualization**
- Toggle visualization `v`, viz settings `y`, viz types `t`, switch to editor `e`, refresh `r`, info sidebar `]`. [Keyboard shortcuts](https://www.metabase.com/docs/latest/exploration-and-organization/keyboard-shortcuts)
- SQL-based charts have limited drill-through: filter by clicking data points, time/map zoom, some column header actions; no drill to unaggregated records, no change of time granularity, no break out. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- Saved SQL questions without parameters get an "Explore results" button that opens a new query-builder question on top of the results. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)

**Result limits and export**
- Table view shows at most 2,000 rows for unaggregated queries and 10,000 for aggregated ones. [Query builder docs](https://www.metabase.com/docs/latest/questions/query-builder/editor)
- Export: CSV, XLSX, JSON, PNG (charts); formatted or raw. Default first 1,048,575 rows; `MB_DOWNLOAD_ROW_LIMIT` raises it for CSV/JSON. XLSX cells truncated at 32,767 chars. Clipboard copy blocked above 1,000,000 cells; truncated results copy only loaded rows. [Exporting results](https://www.metabase.com/docs/latest/questions/sharing/exporting-results)

**Saving, sharing, history**
- Saved SQL questions can be downloaded, turned into models, added to dashboards. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- Up to 15 previous versions; recorded on save, move, revert, trash, verify; viewed in info sidebar > History with a revert arrow. Git-style version control (Remote Sync) is Pro/Enterprise. [History](https://www.metabase.com/docs/latest/exploration-and-organization/history)

**Permissions and paid tiers**
- "Create queries: Query builder and native" controls SQL editor access and is available in open source. "View data" and "Download results" permissions are Pro/Enterprise only. [Data permissions](https://www.metabase.com/docs/latest/permissions/data)
- Also paid: snippet folders/permissions ([Snippets](https://www.metabase.com/docs/latest/questions/native-editor/snippets)); removing Metabase branding from exports ([Exporting](https://www.metabase.com/docs/latest/questions/sharing/exporting-results)); Remote Sync ([History](https://www.metabase.com/docs/latest/exploration-and-organization/history)).

### Inferences
- Core patterns worth copying for a small BI/ELT app: Ctrl/Cmd+Enter with run-selection; click-for-description schema panel with sample values (Calma could add click-to-insert, which Metabase docs do not describe); `{{var}}` to widget; visible row-cap notice; capped history per saved query.
- Snippet global edit rights and silent propagation are a governance risk not worth copying as-is.

### Gaps
- Docs fetched do not describe: results-pane layout, running spinner/elapsed time, cancel button UI, autocomplete trigger rules (min characters, delay), comment-toggle shortcut, optional-clause `[[ ]]` behaviour (the parameters page returned did not cover it), or unsaved-draft autosave.
- Full in-app shortcut list is behind the `?` dialog; the docs page lists no editor-specific shortcuts.

## How does it relate to the visual query builder?

### Takeaway
The bridge is one-way: builder users can preview the generated SQL and convert to SQL, but never back; SQL users can only layer a builder question on top of saved results.

### Cited Findings
- **View SQL** in the builder previews the native query in a sidebar (requires native permission); "convert to SQL" there creates a native question, permanently. [Query builder docs](https://www.metabase.com/docs/latest/questions/query-builder/editor)
- Each builder step has a preview button showing the first 10 rows up to that step; **Visualize** auto-picks a chart. [Query builder docs](https://www.metabase.com/docs/latest/questions/query-builder/editor)
- SQL reuse: `{{#id-name}}` as subquery or CTE; you get the referenced results, and variables cannot be passed into the reference. [Referencing saved questions](https://www.metabase.com/docs/latest/questions/native-editor/referencing-saved-questions-in-queries)

### Inferences
- "Show SQL" plus "open results as a new source" gives a learning path without needing SQL-to-visual parsing, which is a cheap design for a small app.

### Gaps
- No official statement found on why conversion is one-way.

## What makes it easy for non-experts, and where do users struggle?

### Takeaway
Non-experts are served by the query builder and by filter widgets over analyst-written SQL. Recurring pain in the editor is autocomplete quality, poor error localisation, unsaved-state glitches, variable/field-filter setup, and cancel not reaching the warehouse.

### Cited Findings
**Ease**
- Reviewers praise the no-code builder for business users and SQL variables for letting non-technical users filter without seeing SQL; one calls the gap between builder and SQL "a cliff, not a ramp"; another says the SQL editor is competent but no replacement for DataGrip/DBeaver. These are third-party review blogs of uneven reliability, seen only via search summary and not attributable to one page with certainty. [work-management.org](https://work-management.org/analytics/metabase-review/), [digitalbydefault.ai](https://digitalbydefault.ai/blog/metabase-open-source-bi-review-2026)

**Autocomplete**
- Open bug (opened 8 Oct 2026, P3, fix PRs in review): no suggestion popup when text follows the cursor on the same line. [#83981](https://github.com/metabase/metabase/issues/83981)
- Keywords/builtins were prioritised over tables and columns on Tab (closed/fixed, milestone 0.47.5, Oct 2023). [#34601](https://github.com/metabase/metabase/issues/34601)
- Request/bug: matching is prefix-only, so names cannot be found by substring (current status not checked). [#21035](https://github.com/metabase/metabase/issues/21035)
- Popup overlaps modals / related unsaved-warning oddity (search summary). [#68354](https://github.com/metabase/metabase/issues/68354)

**Error messages**
- Errors are passed through from the database. [SQL editor](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- Long-running request to highlight error line/position in the editor; databases differ in what position info they return. [Epic #27468](https://github.com/metabase/metabase/issues/27468), [#78558 move cursor to error line](https://github.com/metabase/metabase/issues/78558), [#13206 position does not match line numbers](https://github.com/metabase/metabase/issues/13206)
- A native query exceeding server timeout showed a confusing render error instead of "Your question took too long" (search summary; status not checked). [#76937](https://github.com/metabase/metabase/issues/76937)

**Unsaved state / saving**
- Open P2 bug: with an unclosed `{{`, the Save button appears/disappears unpredictably with no explanation. [#80942](https://github.com/metabase/metabase/issues/80942)
- Navigating from unsaved SQL to Admin could leave a blank page (search summary). [#82316](https://github.com/metabase/metabase/issues/82316)

**Variables / field filters**
- Official troubleshooting lists: no dropdown values in widget; table aliases require extra alias configuration; "missing FROM clause" errors when the field filter's field is not in the query; `?` JSON operator breaking queries (use `??`). [SQL troubleshooting](https://www.metabase.com/docs/latest/troubleshooting-guide/sql)

**Cancel**
- Forum users report that cancelling in Metabase leaves the query running in Redshift; workaround is a database-side statement timeout (older threads, search summary). [Discourse: Redshift cancel](https://discourse.metabase.com/t/redshift-cancel/7086), [Redshift timed-out query](https://discourse.metabase.com/t/redshift-bombarded-by-timed-out-query/13230)

**Row limits**
- Repeated forum threads about confusion with the 2,000-row cap (older). [Discourse 10707](https://discourse.metabase.com/t/how-can-i-change-default-row-limits-currently-its-2000/10707)

### Inferences
- For Calma: (1) replace at the word under the cursor, rank schema names above keywords, allow substring matching; (2) map DB error positions back to the user's text (accounting for any query rewriting) and jump the cursor there; (3) never hide Save/Run without saying why; keep drafts locally; (4) cancel should kill the server-side query (for ClickHouse, by query_id) and back it with a timeout; (5) label truncation ("showing first N rows") next to the results and on export.

### Gaps
- No reliable quantitative ranking of complaints; GitHub reaction counts were not collected.
- No specific report found about losing unsaved SQL on query run/cancel.
- Current status of #625, #13206, #27468, #21035, #76937, #78558 not individually verified.
- Forum threads on cancel and limits are old; behaviour in 2026 versions was not re-verified.
