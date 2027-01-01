# Query editors in other tools, SQL editor UX/accessibility guidance, and editor/grid libraries for a React SPA

Researched 2026-12-27. "Measured" figures come from a local build run that day (method under the libraries section), not from a published source.

## (a) What ease-of-use features stand out in other query editors?

### Takeaway
The shared baseline is: Ctrl/Cmd+Enter to run, run selection (or statement at cursor), alias-aware schema autocomplete, a searchable schema browser with click-to-insert, query history, format SQL, cancel, a default row limit and CSV export. The differentiators are live validation with cost estimate (BigQuery), automatic column stats (Snowsight), generating SQL from table clicks or grid filters (Lightdash, ClickHouse, Mode), and cell inspector / in-result search (ClickHouse).

### Cited Findings

**Snowflake Snowsight** — [Snowflake docs](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)
- Autocomplete covers keywords, functions, aliases, tables, columns; selecting a function shows syntax and description; table aliases are tracked — [Snowflake](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)
- Run the statement at the cursor, or Run All; Format query; database explorer inserts qualified names or column lists into the editor — [Snowflake](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)
- Grid: arrow-key navigation like a spreadsheet, select cells/rows/columns/ranges and copy, sort, chart view, CSV/TSV download — [Snowflake](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)
- Automatic column stats (filled/empty meters, histograms, categorical frequencies) for up to 1 million rows — [Snowflake](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)
- History: up to 25 queries per worksheet from the last 14 days, with status, duration, text; selecting a row reloads its results — [Snowflake](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)

**BigQuery console** — [Google docs](https://docs.cloud.google.com/bigquery/docs/running-queries)
- Validates as you type (check mark, or exclamation with error message) and shows the amount of data the query will process before running — [Google](https://docs.cloud.google.com/bigquery/docs/running-queries)
- Optional parser-based auto-completion; a Reference panel inserts snippets and field names — [Google](https://docs.cloud.google.com/bigquery/docs/running-queries)

**Databricks SQL editor**
- Autocomplete is alias-aware (`t.` suggests the aliased table's columns) and can reference query snippets; schema browser has name search, type filter, refresh, insert into editor; auto-named drafts — [Databricks: write queries](https://docs.databricks.com/aws/en/sql/user/sql-editor/write-queries)
- Multi-statement tabs; "Run all statements" and "Limit 1000" on by default; Run button shows the limit, e.g. "Run (1000)"; results capped at 64,000 rows or 10 MB; Cancel — [Databricks: run queries](https://docs.databricks.com/aws/en/sql/user/sql-editor/run-queries)
- Shortcuts: Cmd/Ctrl+Enter run; Cmd/Ctrl+Shift+Enter run highlighted statement; Ctrl+Space autocomplete; Cmd/Ctrl+Shift+F format; Esc then H shows all shortcuts — [Databricks: shortcuts](https://docs.databricks.com/aws/en/sql/user/sql-editor/keyboard-shortcuts)
- One result per statement, visualisations as result tabs, result filters, CSV/TSV/Excel download up to about 5 GB; NULL is displayed/copied as literal `null` — [Databricks: results](https://docs.databricks.com/aws/en/sql/user/sql-editor/results)
- Parameter widgets, command palette, code folding, comments, version history, AI assistant — [Databricks: overview](https://docs.databricks.com/aws/en/sql/user/sql-editor/)

**ClickHouse Cloud SQL console** — [ClickHouse docs](https://clickhouse.com/docs/integrations/sql-clients/sql-console)
- Table list with expandable columns and types; click a table to browse data; build sorts/filters in UI, then "Create query" turns them into SQL — [ClickHouse](https://clickhouse.com/docs/integrations/sql-clients/sql-console)
- Cmd/Ctrl+Enter runs; run all, run selected, or run at cursor (Cmd/Ctrl+Shift+Enter); the statement at cursor flashes on execution; Run turns into Cancel, Esc also cancels, partial results persist; Cmd/Ctrl+S saves — [ClickHouse](https://clickhouse.com/docs/integrations/sql-clients/sql-console)
- Cell inspector for large values; search within results; optional pagination; CSV export; copy preserves structure into spreadsheets; AI "Generate SQL" and "Fix Query" — [ClickHouse](https://clickhouse.com/docs/integrations/sql-clients/sql-console)

**Mode** — [Mode help: Querying data](https://mode.com/help/articles/querying-data/)
- Editor is built on Ace with context-aware autocomplete (tables, columns, keywords, Definitions); run selection; Format SQL (click again to revert); "Limit 100" checkbox on by default; history keeps raw and rendered SQL plus returned data and can restore into the editor — [Mode](https://mode.com/help/articles/querying-data/)
- Schema browser: search, column type icons, pinned tables (auto-pinned on query), play button that returns a 100-row sample (disabled for pay-per-query DBs) — [Mode](https://mode.com/help/articles/querying-data/)

**Hex**
- SQL cells offer autocomplete and caching; Data browser can be opened from the cell, searched with `database:`, `schema:`, `table:` prefixes, shows warehouse/dbt metadata, supports pinning and schema refresh — [Hex SQL cells](https://learn.hex.tech/docs/cell-types/sql-cells/overview), [Hex Data browser](https://learn.hex.tech/docs/explore-data/data-browser) (taken from search-result summaries; pages not fetched in full)

**DBeaver**
- Failed queries get an error icon beside the text with tooltip; optional semantic analysis highlights unknown tables/columns; Ctrl+Space completion — [DBeaver SQL code editor](https://dbeaver.com/docs/dbeaver/25.3/SQL-Code-Editor/), [DBeaver SQL editor](https://dbeaver.com/docs/dbeaver/24.3/SQL-Editor/) (search-result summaries)
- Ctrl+Enter runs statement at cursor or selection; Alt+X runs script (CloudBeaver web) — [CloudBeaver SQL editor](https://dbeaver.com/docs/cloudbeaver/24.0/SQL-Editor) (search-result summary)

**Lightdash SQL runner** — [Lightdash docs](https://docs.lightdash.com/guides/developer/sql-runner)
- Layout: table list, selected table schema, SQL editor, results. Clicking a table while the editor is empty starts a `SELECT *`; on BigQuery partitioned tables it adds a partition `WHERE` — [Lightdash](https://docs.lightdash.com/guides/developer/sql-runner)
- Shows up to 500 rows (separate from SQL LIMIT); session query history button; share link for drafts; Chart tab; save as virtual view or write back to dbt — [Lightdash](https://docs.lightdash.com/guides/developer/sql-runner)

**Metabase**
- Cmd/Ctrl+Enter; run highlighted selection; shared snippets; variables rendered as filter widgets; format button (not for SQLite/SQL Server); database errors passed through unchanged — [Metabase docs](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)
- Autocomplete for keywords, tables, columns; "data reference" sidebar; start from a model — [Metabase SQL editor](https://www.metabase.com/features/sql-editor)

**Superset SQL Lab**
- Keyboard map in source: run (Ctrl+R, Ctrl+Enter, Alt+Enter), run current query (Ctrl+Shift+Enter), stop, new tab, previous/next tab, format (Ctrl+Shift+F), find/replace; a button lists the shortcuts in the UI — [Superset KeyboardShortcutButton source](https://raw.githubusercontent.com/apache/superset/master/superset-frontend/src/SqlLab/components/KeyboardShortcutButton/index.tsx)
- Source components include query history, table preview, query limit selector, cost estimate button, auto-refresh, save/share/schedule query, template parameters editor, text size editor, tabbed editors — [Superset SqlLab components](https://github.com/apache/superset/tree/master/superset-frontend/src/SqlLab/components)

### Inferences
- A low-cost, high-value set for a small app: run selection/statement-at-cursor, cancel, default row limit visible on the Run button, schema browser with search and click-to-insert, alias-aware autocomplete, local history that restores SQL, format, inline error at position, cell inspector, CSV/copy, a visible shortcut help.
- Live dry-run validation and column stats need backend/engine support; treat them as later phases.

### Gaps
- Evidence: no source found for a SQL console/runner; its docs describe SQL-in-Markdown reports with CLI preview ([Evidence docs](https://docs.evidence.dev/)).
- Official Superset SQL Lab feature page could not be fetched (site timed out; guessed repo paths returned 404), so Superset findings rest on source code only.
- BigQuery keyboard shortcuts and history UI were not on the fetched page.
- ClickHouse Cloud console autocomplete behaviour was not described on the fetched page.

## (b) What guidance exists on SQL editors, result grids, errors, empty states and keyboard access?

### Takeaway
SQL-specific research says error messages help most when they give precise position, a plain-language cause and a fix hint. W3C requires that the editor never trap keyboard focus; Monaco traps Tab by default, CodeMirror by default does not.

### Cited Findings

**Keyboard trap**
- WCAG 2.1.2: focus that can be moved to a component by keyboard must be movable away by keyboard; if this needs more than unmodified arrow/Tab or other standard exit methods, the user must be advised of the method. The page's rich-text-editor example uses Tab for indent and Alt+F10 to leave, and passes because users are told — [W3C Understanding 2.1.2](https://www.w3.org/WAI/WCAG22/Understanding/no-keyboard-trap.html)
- CodeMirror does not handle Tab by default, deliberately, to pass that criterion. Escape then Tab always moves focus; default keymap binds Ctrl-m (Shift-Alt-m on macOS) to toggle tab-focus mode. If Tab is bound (`indentWithTab`), the docs ask that the escape hatch be mentioned in documentation — [CodeMirror Tab example](https://codemirror.net/examples/tab/)
- Monaco by default inserts a Tab in editable editors and does not move focus; Ctrl+M (Ctrl+Shift+M on macOS) toggles this — [Monaco accessibility guide](https://github.com/microsoft/monaco-editor/wiki/Monaco-Editor-Accessibility-Guide)

**Result grids**
- APG grid keys: arrows move cell by cell without wrapping rows; Page Up/Down; Home/End within row; Ctrl+Home/End to first/last cell; Ctrl+Space / Shift+Space / Ctrl+A select column/row/all — [W3C APG grid](https://www.w3.org/WAI/ARIA/apg/patterns/grid/)
- When not all rows are in the DOM, set `aria-rowcount` to the total and `aria-rowindex` on rows/cells; Ctrl+End may otherwise land on the last DOM row rather than the last data row — [W3C APG grid](https://www.w3.org/WAI/ARIA/apg/patterns/grid/)
- Freeze header row (and header column) when the table exceeds the screen; use borders/zebra/hover to keep place; make the first column a human-readable identifier; make hide/reorder discoverable with a non-drag alternative; make sorting easy — [NN/g: Data tables](https://www.nngroup.com/articles/data-tables/)

**Error messages**
- Study of 165 participants (2,052 answers), PostgreSQL novices: the most effective elements are the precise error position, a clear natural-language statement of what is wrong, and hints on how to fix it — [Taipalus et al., ACM TOCE 2025](https://dbs-research.github.io/pdf/2025_postgresql.pdf)
- Related framework study across eight DBMSs with 311 participants proposes nine design guidelines — [Taipalus et al., TOSEM 2023](https://dbs-research.github.io/pdf/2023_framework.pdf) (search-result summary only)
- NN/g: show the error near its source; redundant indicators, not colour alone; do not flag prematurely; plain language; specific; constructive; no blame; preserve the user's input; reduce correction effort (offer likely fixes) — [NN/g: Error messages](https://www.nngroup.com/articles/error-message-guidelines/)

**Empty states**
- Use them to (1) communicate system status (loading vs no results), (2) teach what the area does, (3) give a direct path to the key task — [NN/g: Empty states](https://www.nngroup.com/articles/empty-state-interface-design/)

**Waiting**
- About 0.1 s feels instantaneous; 1 s keeps flow of thought; 10 s is the limit of attention, beyond which users need feedback on expected completion and may switch tasks — [NN/g: Response time limits](https://www.nngroup.com/articles/response-times-3-important-limits/)

### Inferences
- Error panel design: show line/column, underline it in the editor, keep the raw engine message, add a hint when recognisable (unknown column, then nearest-name suggestion). Never clear the SQL or move the cursor unexpectedly.
- Distinct result-pane states: never run (hint plus sample query), running (elapsed time, cancel), success with 0 rows, error, cancelled, truncated at limit.
- With CodeMirror plus `indentWithTab`, show "Esc then Tab to leave editor" in visible helper text or the shortcut panel.

### Gaps
- Found no published usability study of graphical SQL editor interfaces (as opposed to DBMS error messages).
- Found no NN/g or W3C guidance specific to SQL editors.
- The NN/g data-tables page as fetched gave no cell-alignment guidance.

## (c) CodeMirror 6 vs Monaco vs Ace, and virtualised result grids

### Takeaway
For an embedded single-binary SPA, CodeMirror 6 with `@codemirror/lang-sql` is the best fit: about 146 KiB gzip (measured) against about 164 KiB for Ace and about 732 KiB plus worker and CSS for a minimal Monaco, with built-in schema completion and a no-trap Tab default. None of the three ships a ClickHouse or DataFusion dialect. For grids, TanStack Virtual adds about 13 KiB gzip.

### Cited Findings

**Measurement method (this session, 2026-12-27).** Packages installed from npm; each entry bundled with esbuild 0.28.2 `--bundle --minify --format=esm`, gzip -9, React/ReactDOM external. Numbers are bytes; temporary scratch project, not kept.

| Build | Minified | Gzip |
|---|---|---|
| CodeMirror 6: `basicSetup` + lang-sql (PostgreSQL, schema) + `indentWithTab` | 453,832 | 149,795 |
| Ace: core + mode-pgsql + ext-language_tools + 1 theme | 596,711 | 168,129 |
| Monaco: `editor.api` + pgsql definition only (JS) | 2,860,277 | 749,131 (+14,387 CSS) |
| Monaco editor worker (separate file) | 345,725 | 102,247 |
| Monaco: full `import "monaco-editor"` main chunk (excluding workers) | 4,661,997 | 1,210,927 |

- The Ace and CodeMirror builds are not feature-identical (CodeMirror `basicSetup` includes search, folding, lint keymap; the Ace build includes no searchbox extension).

**Third-party corroboration**
- Miro (older, min+gzip): Monaco over 2 MB, Ace 98 KB, CodeMirror 6 124 KB — [Miro engineering](https://medium.com/miro-engineering/how-we-integrated-a-code-editor-on-the-miro-canvas-a41e0eff7f21) (search-result summary)
- Sourcegraph: Monaco was about 2.4 MB, 40% of search-page JS; moving to CodeMirror cut that page's JS by 43% to 3.4 MB — [Sourcegraph](https://sourcegraph.com/blog/migrating-monaco-codemirror) (search-result summary)
- Replit describes CodeMirror as significantly lighter and more customisable than Monaco, and replaced Ace with CodeMirror on mobile — [Replit](https://replit.com/blog/codemirror) (search-result summary)

**Versions and licences** (from installed package.json, 2026-12-27)
- `codemirror` 6.0.2, `@codemirror/lang-sql` 6.10.0, `@codemirror/view` 6.44.5: MIT — [npm lang-sql](https://www.npmjs.com/package/@codemirror/lang-sql)
- `monaco-editor` 0.58.0: MIT — [npm](https://www.npmjs.com/package/monaco-editor)
- `ace-builds` 1.45.2: BSD-3-Clause — [npm](https://www.npmjs.com/package/ace-builds)
- lang-sql's GitHub repo has moved to code.haverbeke.berlin — [lang-sql README](https://raw.githubusercontent.com/codemirror/lang-sql/main/README.md)

**Dialects**
- lang-sql exports StandardSQL, PostgreSQL, MySQL, MariaSQL, MSSQL, SQLite, Cassandra, PLSQL; `SQLDialect.define` creates new ones from keyword/type/builtin lists and lexing options. No ClickHouse dialect — [lang-sql README](https://raw.githubusercontent.com/codemirror/lang-sql/main/README.md), verified in the package's `dist/index.d.ts`
- Monaco 0.58 ships `sql`, `mysql`, `pgsql` definitions; no ClickHouse one found in the package — [npm monaco-editor](https://www.npmjs.com/package/monaco-editor)
- Ace ships modes `sql`, `pgsql`, `mysql`, `plsql`, `sqlserver`; no ClickHouse mode found in `src-noconflict` — [npm ace-builds](https://www.npmjs.com/package/ace-builds)
- DataFusion's parser has a `datafusion.sql_parser.dialect` setting, default `generic`, supporting Generic, MySQL, PostgreSQL, ClickHouse, DuckDB and others — [DataFusion configs](https://raw.githubusercontent.com/apache/datafusion/main/docs/source/user-guide/configs.md)

**Schema-aware autocomplete API**
- CodeMirror: `sql({dialect, schema, defaultTable, defaultSchema, upperCaseKeywords, keywordCompletion})`; `schema` is a nested namespace of schemas, tables, columns with optional custom completion objects; `schemaCompletionSource` and `keywordCompletionSource` are exported for composition — [lang-sql README](https://raw.githubusercontent.com/codemirror/lang-sql/main/README.md)
- Monaco: no schema option for SQL; completions are written with `languages.registerCompletionItemProvider` — [Monaco API docs](https://microsoft.github.io/monaco-editor/docs.html)
- Ace: custom completers through `ext-language_tools` (`addCompleter`) — [npm ace-builds](https://www.npmjs.com/package/ace-builds)

**Accessibility**
- CodeMirror: content has `role="textbox"`, `aria-multiline`; autocomplete sets `aria-autocomplete="list"` (seen in package dist); `contentAttributes` facet adds attributes such as a label; an announce effect writes to an `aria-live="polite"` region — [CodeMirror reference](https://codemirror.net/docs/ref/)
- Monaco: command palette (F1) for mouse-free use, high-contrast theme, screen-reader support by paging text, F8/Shift+F8 error navigation; Tab trapped by default — [Monaco accessibility guide](https://github.com/microsoft/monaco-editor/wiki/Monaco-Editor-Accessibility-Guide)
- Ace: typings expose `enableKeyboardAccessibility` and `textInputAriaLabel` options — [npm ace-builds](https://www.npmjs.com/package/ace-builds)

**Grid / virtualisation options** (same method; gzip bytes, React external)

| Package (version, licence) | Gzip | What it is |
|---|---|---|
| react-window 2.5.7, MIT (`List`, `Grid`) | 7,560 | windowing primitives — [npm](https://www.npmjs.com/package/react-window) |
| `@tanstack/react-virtual` 3.15.4, MIT | 13,507 | headless virtualiser; you write the markup — [docs](https://tanstack.com/virtual/latest) |
| react-virtuoso 4.18.28, MIT (`TableVirtuoso`) | 21,775 | ready table component — [npm](https://www.npmjs.com/package/react-virtuoso) |
| `@glideapps/glide-data-grid` 6.0.3, MIT (`DataEditor`, JS only) | 107,753 | canvas data grid — [npm](https://www.npmjs.com/package/@glideapps/glide-data-grid) |

### Inferences
- Recommendation: CodeMirror 6 + lang-sql, lazy-loaded on the console route. Because the dialect is only used for highlighting/keywords client-side, use PostgreSQL as the base for DataFusion, or `SQLDialect.define` a small ClickHouse/DataFusion dialect with the engine's function list.
- If the app already ships another editor, compare against that before switching (not checked here; other researchers cover the codebase).
- For rows capped at a few thousand, TanStack Virtual with a semantic table/ARIA grid keeps size small and allows APG keyboard behaviour; the keyboard navigation, selection and copy logic must be written by hand. Canvas grids give these features at about 8 times the size.

### Gaps
- Total size includes files a single-binary server may or may not serve compressed; raw embedded bytes are the minified figures.
- No screen-reader testing was done, and no independent comparative accessibility audit of the three editors was found.
- Accessibility of glide-data-grid and react-virtuoso was not researched.
- `@tanstack/react-table` 9.3.8 was installed but not measured.
- bundlephobia was not queried; local builds were used instead.
