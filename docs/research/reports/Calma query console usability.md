# The Calma query console should help people write

The Calma query console already runs SQL safely, but it does not help anyone write it: there is no schema browser, autocomplete, syntax highlighting, history, cancel or export (`calma/web/src/QueryConsole.tsx:143-151`, `:168-218`). A good version does not need to copy all of Apache Superset SQL Lab. One good editor built on CodeMirror 6 is enough, with a clickable schema browser, run selection, cancel, a draft that is not lost, errors that point at their position, and CSV export. The first two need no new endpoint, because the connectors API already returns tables, columns, data types, primary keys, row counts and the `isQueryable` flag. What should set Calma apart is query history on the server, because the product exists to document and track every ELT/ETL process. This report uses public documentation, issues and source code, and a reading of the Calma code as of 27 December 2026. No comparison tool was run, and Calma was not tested with users.

Line numbers refer to the code of that date, before Spec 04 was built.

## The foundation is safe, the experience is not there yet

What exists: a connector list, "Max rows" and "Timeout ms" inputs, a textarea containing `SELECT 1 AS ok`, a Run query button, Ctrl/Cmd+Enter, an error box with code and message, and a result table that shows the Arrow type, `NULL`, row count, elapsed ms and a truncated badge (`QueryConsole.tsx:29-31`, `:71-76`, `:155-218`). On the server, `POST /api/v1/query/execute` is open only to admins and editors and runs an SQL AST guard before it touches a database (`calma/crates/calma-api/src/routes/query.rs:77`, `:118-120`). Its defaults are 30 seconds, 10,000 rows and 5 MiB; an operator can raise them up to 60 seconds, 50,000 rows and 20 MiB (`calma/crates/calma-core/src/config.rs`). PostgreSQL runs in a `READ ONLY` transaction with `statement_timeout` (`calma-connector/src/postgres.rs:620-637`); ClickHouse runs with `readonly=2` and `max_execution_time` (`calma-connector/src/clickhouse.rs:173-185`). This matches Superset's own advice to back parser-based protection with a read-only database account ([Superset security](https://github.com/apache/superset/blob/master/docs/admin_docs/security/security.mdx)).

Three details in the code shape the UX. First, the guard refuses more than one statement (`sqlguard.rs:187-190`), so a user who keeps several queries in one editor needs **run selection or run statement at cursor**. Second, the guard and the ClickHouse engine trim the SQL (`sqlguard.rs:169`, and `clickhouse.rs` before it adds `FORMAT ArrowStream`), so an error position must be corrected for the original text and for the selection. Third, the result table puts every row into the DOM (`QueryConsole.tsx:200-213`), although the server can allow 50,000 rows. HYPOTHESIS (not tested): rendering tens of thousands of rows makes the browser slow; test with 10,000 and 50,000 rows and measure the render time.

## The comparison tools share the same basic pattern

Metabase is a simple one-statement editor with a data reference, variables and snippets in a sidebar ([Metabase glossary](https://www.metabase.com/glossary/native_query_editor)). Redash also has one query per page: schema browser on the left, editor on top, result below ([QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)). SQL Lab is closest to an IDE, with tabs, history, table preview and a hand-off to charts ([SqlLab components](https://github.com/apache/superset/tree/master/superset-frontend/src/SqlLab/components)). In the table, "not checked" means this research did not verify it, not that the feature is missing.

| Feature | Calma today | Metabase | Superset SQL Lab | Redash | Other tools |
|---|---|---|---|---|---|
| Schema browser | No | Yes, with descriptions and sample values ([docs](https://www.metabase.com/docs/latest/exploration-and-organization/data-model-reference)) | Yes, with a 100-row preview ([constants](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts)) | Yes, search and insert ([docs](https://redash.io/help/user-guide/querying/writing-queries/)) | Snowsight, Databricks: insert into the editor |
| Autocomplete | No | Yes ([feature page](https://www.metabase.com/features/sql-editor)) | Yes, ranked ([useKeywords](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/EditorWrapper/useKeywords.ts)) | Yes ([docs](https://redash.io/help/user-guide/querying/writing-queries/)) | Databricks: understands aliases ([docs](https://docs.databricks.com/aws/en/sql/user/sql-editor/write-queries)) |
| Run selection | No | Yes ([docs](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)) | Yes | Yes | ClickHouse Cloud: also statement at cursor |
| Cancel | No | A shortcut exists (weak evidence, details not checked) | Yes, best effort ([docs](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx)) | Yes, with a timer ([source](https://github.com/getredash/redash/blob/master/client/app/pages/queries/components/QueryExecutionStatus.jsx)) | ClickHouse Cloud: Run becomes Cancel |
| Default row limit | 1,000, visible in an input | The table shows at most 2,000 ([docs](https://www.metabase.com/docs/latest/questions/query-builder/editor)) | 1,000, at most 100,000 ([config](https://github.com/apache/superset/blob/master/superset/config.py)) | 1,000, can be turned off | Databricks: a "Run (1000)" button ([docs](https://docs.databricks.com/aws/en/sql/user/sql-editor/run-queries)) |
| Query history | No | Versions per saved question, at most 15 ([docs](https://www.metabase.com/docs/latest/exploration-and-organization/history)) | Yes | Not checked | Snowsight: 25 per worksheet, 14 days ([docs](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)) |
| Saved queries | No | Yes | Yes, server-side tabs | Yes, draft then publish | ClickHouse Cloud: Cmd/Ctrl+S |
| Multiple tabs | No | Not checked | Yes | No (one query per page) | Databricks: yes |
| Export | No | CSV, XLSX, JSON ([docs](https://www.metabase.com/docs/latest/questions/sharing/exporting-results)) | CSV, clipboard | CSV, TSV, Excel | Snowsight: CSV, TSV |
| Format SQL | No | Yes, except SQLite and SQL Server | Yes | Yes | Mode, Databricks: yes |
| Parameters | No | `{{var}}` becomes a widget ([docs](https://www.metabase.com/docs/latest/questions/native-editor/sql-parameters)) | Jinja, off by default | `{{name}}` becomes a widget ([docs](https://redash.io/help/user-guide/querying/query-parameters/)) | Databricks: widgets |

The overlap is clear: schema browser, autocomplete, run selection and export are standard. Other tools stand out with features such as validation and cost estimates while typing in BigQuery ([docs](https://docs.cloud.google.com/bigquery/docs/running-queries)), automatic column statistics in Snowsight, or the cell inspector of ClickHouse Cloud ([docs](https://clickhouse.com/docs/integrations/sql-clients/sql-console)). Those can wait.

## User complaints show what not to copy

The complaints that repeat are not about missing advanced features but about **lost work and misleading status**. Superset has lost typed text while a tab was autosaving ([#46016](https://github.com/apache/superset/issues/46016)). Its Stop can show "Query was stopped" while the engine keeps running the query ([docs](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx)). Running several statements shows only the last result ([#43067](https://github.com/apache/superset/discussions/43067)), and choosing a table triggers many requests and a preview query ([#24115](https://github.com/apache/superset/discussions/24115)). Metabase has a bug where autocomplete does not open when text follows the cursor ([#83981](https://github.com/metabase/metabase/issues/83981)), an old request to highlight the error position ([#27468](https://github.com/metabase/metabase/issues/27468)), and a Save button that appears and disappears without explanation ([#80942](https://github.com/metabase/metabase/issues/80942)). Redash's SQL formatter breaks PostgreSQL JSON operators ([#5644](https://github.com/getredash/redash/issues/5644)).

The design rules for Calma follow from this. A draft must survive leaving the page and reloading it. Cancel must be honest about whether the query in the warehouse stops too. Clicking a table must not run a query. A cut result must name the limit that cut it. A study of 165 PostgreSQL beginners found that error messages help most when they contain **the exact position, a clear explanation and a hint for the fix** ([Taipalus et al., 2025](https://dbs-research.github.io/pdf/2025_postgresql.pdf)). Nielsen Norman Group adds that an error belongs next to its source and the user's input must be kept ([NN/g](https://www.nngroup.com/articles/error-message-guidelines/)), and that a wait above 10 seconds needs feedback ([NN/g](https://www.nngroup.com/articles/response-times-3-important-limits/)). The result panel therefore needs separate states: not yet run (with an example query), running (timer and Cancel), zero rows, error, cancelled and truncated.

## Priorities: eleven are required, the rest can follow

Every row is a RECOMMENDATION. The basis column names the evidence in the Calma code or in the comparison tools; the effect on ease of use was not tested with users.

| Priority | Feature | Smallest form | Basis |
|---|---|---|---|
| Required | SQL editor | CodeMirror 6, syntax highlighting, line numbers | plain textarea, `QueryConsole.tsx:143` |
| Required | Schema browser | Search, expand columns and types, click to insert; non-queryable tables marked for non-admins | connectors API; `sqlguard.rs:552` |
| Required | Autocomplete | Tables and columns from the same data, understands aliases | connectors API; Redash, Superset, Databricks |
| Required | Run selection / statement at cursor | The button label changes, e.g. "Run selection" | `sqlguard.rs:187`; Superset, Redash |
| Required | Cancel and timer | Cancel button, running clock | Redash, ClickHouse Cloud; `QueryConsole.tsx:139` |
| Required | Draft persistence | `localStorage` per user and connector | only `useState`, `QueryConsole.tsx:29`; #46016 |
| Required | Errors that point at a position | Mark line and column, keep the original message, add a hint | Taipalus; NN/g |
| Required | Clear limits and truncation | "Run (limit 1,000)", "showing the first N rows"; timeout in an advanced menu | Databricks, Superset |
| Required | Export | CSV download and copy of the loaded rows, with a warning when truncated | Metabase, Superset, Redash |
| Required | A grid that does not freeze the browser | Pagination or virtualisation | `QueryConsole.tsx:200` |
| Required | Keyboard accessibility | Focus can leave the editor, shortcuts are visible | [WCAG 2.1.2](https://www.w3.org/WAI/WCAG22/Understanding/no-keyboard-trap.html) |
| Should | Query history on the server | Who, when, connector, SQL, status, duration, row count | product goal; `query.rs:72-150` records nothing |
| Should | Saved queries | Name, description, owner | product goal; all comparison tools |
| Should | Column sort and cell inspector | Sort the loaded rows in the client, with a label | [NN/g tables](https://www.nngroup.com/articles/data-tables/); ClickHouse Cloud |
| Should | Format SQL | Can be undone, tested on the operators of each dialect | Redash #5644 |
| Should | Multiple tabs | A local draft per tab | Superset, Databricks |
| Later | `{{var}}` parameters, snippets, charts from a result | Typed widgets, not Jinja | Metabase, Redash |
| Later | AI assistance, dry run or cost estimate, column statistics | Need backend support | BigQuery, Snowsight |

Two required items have a server side. **Cancel** in the browser alone only ends the wait. Reading `clickhouse.rs` found no `query_id` or cancel, and it is unknown whether a query keeps running after the request is dropped. To check: run a slow query, drop the request, then look at `system.processes` in ClickHouse and `pg_stat_activity` in PostgreSQL. Until that is proven, the UI should only say that it stopped waiting. **Error positions** depend on the message format of the parser and of each engine, which is NOT VERIFIED; test one syntax error and one wrong column per connector.

Query history stores SQL text, which can contain sensitive literals. Because an admin may read non-queryable tables, history should be visible only to its owner and to admins, with a retention set in the spec. In Metabase every native query user can change a snippet, and the change spreads to everyone who uses it ([docs](https://www.metabase.com/docs/latest/questions/native-editor/snippets)); do not copy that rule blindly for saved queries.

## CodeMirror 6 fits a single binary best

The Calma JS bundle is 948,109 bytes minified today, with only react, react-dom and echarts as dependencies. Local measurements on 27 December 2026 (esbuild, minify, gzip -9, React outside the bundle):

| Library (licence) | Minified | Gzip | Schema autocomplete |
|---|---|---|---|
| [CodeMirror 6 + lang-sql](https://www.npmjs.com/package/@codemirror/lang-sql) (MIT) | 453,832 bytes | **149,795 bytes** | Built in, through the `schema` option ([README](https://raw.githubusercontent.com/codemirror/lang-sql/main/README.md)) |
| [Ace](https://www.npmjs.com/package/ace-builds) (BSD-3-Clause) | 596,711 bytes | 168,129 bytes | Custom completer |
| [Monaco](https://www.npmjs.com/package/monaco-editor), API + pgsql (MIT) | 2,860,277 bytes + worker 345,725 | 749,131 bytes + worker 102,247 + CSS 14,387 | Has to be written |

The Ace and CodeMirror builds do not have identical features, so their difference is only indicative. The gap to Monaco is much larger, in line with Sourcegraph, which cut the JavaScript of its search page by moving from Monaco to CodeMirror ([Sourcegraph](https://sourcegraph.com/blog/migrating-monaco-codemirror)). **Choose CodeMirror 6.** It does not capture Tab by default ([CodeMirror](https://codemirror.net/examples/tab/)), while Monaco does ([Monaco guide](https://github.com/microsoft/monaco-editor/wiki/Monaco-Editor-Accessibility-Guide)). If Tab indents, show the hint "Esc, then Tab to leave". The size above still adds about half of today's minified bundle, so load the editor lazily, only on the console page.

lang-sql has a PostgreSQL dialect but none for ClickHouse or DataFusion. Use PostgreSQL for PostgreSQL, and for the other two start from the standard or PostgreSQL dialect and add keywords with `SQLDialect.define`. This affects only highlighting and suggestions; validation stays on the server. For the grid, start with pagination and no new dependency. If long scrolling is needed, [`@tanstack/react-virtual`](https://tanstack.com/virtual/latest) adds 13,507 bytes gzip in the same measurement, while the canvas grid Glide adds 107,753 bytes. SQL formatting libraries were not measured.

## Conclusion

Most of the distance to a usable console is in the frontend: schema metadata is available and the server protection works. The work splits in two. The first stage is every required item, with cancel on the server and the error position format checked first, because they decide what the UI may promise. The second stage is history and saved queries on the server.

Calma's opportunity is not a more complete IDE than SQL Lab, but a console that leaves a record: who ran what, on which connector, with what result, and useful queries that get a name and an explanation. This research did not answer who the console users really are (analysts fluent in SQL, or occasional editors) and how many rows they usually need. Both answers decide how soon parameter widgets and a virtualised grid are needed.
