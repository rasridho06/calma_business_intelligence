# Calma — Discussion Summary (2026-12-23)

Working notes from the Spec 02 sessions, as input for the planned refactor.

## 1. Where the project stands

- Calma is a single-binary control plane and query plane (Rust + React) for the Lentera BI platform.
- Spec 01 (connectors, query, sync, BI, VCS) is on `main`.
- Spec 02 M1 + M2 (dbt projects, data contracts, run queue, worker) is in PR #14 on `feat/spec-02-dbt-lineage`, not yet merged.
- Spec 02 M3 (lineage, impact analysis, dbt view in the SPA) is planned, **not started**.

## 2. Milestone M2 (earlier session)

Implemented in `ba5d70a..8dfc106`: run queue and leases, `uv` runtime probe, runner, worker, endpoints, container tests. A review found 3 Critical and 9 Important issues, which were fixed.

## 3. Milestone M3 plan

`docs/superpowers/plans/2026-12-23-calma-spec-02-m3-lineage-impact-studio.md`

- Table graph, column lineage, BFS impact over HEAD and published commits, API, SPA tab, review.
- Design choices: lineage is computed on read (no migration); the graph is hand-written SVG (no new npm dependency).

## 4. First review of PR #14 and fixes

The review found 9 Important issues and 1 nit, and CI was failing.

| Problem | Fix |
|---|---|
| Connector password readable through dbt Jinja | `DBT_ENV_SECRET_` prefix, Jinja rejected in profile fields (partial, see section 5) |
| Manifest fields stored unredacted | Redacted before persisting |
| Relative `CALMA_DATA_DIR` broke dbt runs | Resolved to an absolute path |
| ClickHouse failed when `targetSchema` differed from the database | See section 6 |
| ClickHouse `Date`/`DateTime` contract checks wrong | Probe the native type |
| `git archive` bundles rejected | PAX header skipped |
| Upload could replace sources during a run | Lock and re-check |
| Run directories never removed | Removed after each run |
| Grandchild processes orphaned on cancel | Process group always killed |
| Unit tests and operations counted as models | Counting fixed |

CI also exposed a test-setup error and a real race where `profiles/` outlived a finished run. One Spec 01 access-log test failed once and passed on rerun; the cause is unknown.

## 5. Decision: `editor` and the connector credential

Anyone who can upload dbt project code can read the target connector's credential (see FR-6, "Known limit"). Accepted for now because the project is early and has a single trusted editor. Revisit before anyone else gets the `editor` role.

## 6. Second review

- A ClickHouse run now fails unless `targetSchema` equals the connector database.
- Added regression tests for the empty `dbt deps` password and the enqueue lock.

## 7. Manual testing

- A local launcher script builds and starts Calma and opens the browser.
- The browser covers connectors, CSV/Parquet upload, the query console, BI Studio, publishing, and sync pipelines. dbt has no UI yet.
- A real `dbt run` has not been tried locally (no PostgreSQL or ClickHouse server on the machine).
- Feedback: UI instructions must name the exact tabs, fields, and buttons. The BI Studio flow (build → commit → preview → publish) is not self-explanatory.

## 8. Open items

- dbt models with a custom `schema` are not discovered after a ClickHouse run.
- Deleting a project during a bundle upload can leave its source directory behind.
- Grandchild processes do not get the full 5-second grace window before `SIGKILL` (FR-9).
- A bundle upload holds the global workspace lock while extracting.
- The flaky access-log test is not investigated.
- Merge PR #14, then start M3.

## 9. Input for the refactor

Largest files (`wc -l`, 2026-12-23):

| Lines | File (under `calma/`) |
|---|---|
| 3756 | `crates/calma-store/src/sqlite.rs` |
| 2126 | `web/src/BiStudioPanel.tsx` |
| 1921 | `crates/calma-sync/src/pg_reader.rs` |
| 1901 | `crates/calma-bi/src/compiler.rs` |
| 1362 | `crates/calma-api/src/routes/dbt.rs` |
| 1072 | `crates/calma-bi/src/diff_blame.rs` |
| 1047 | `crates/calma-api/src/routes/sync_pipelines.rs` |
| 1041 | `crates/calma-api/src/routes/connectors.rs` |

Suggested order (based on file size only; not every file was reviewed with refactoring in mind):

1. Merge PR #14 first, so the refactor does not mix with features.
2. Split `sqlite.rs` by domain.
3. Split `BiStudioPanel.tsx` by sub-tab, and make the flow clearer while doing so.
4. Split `routes/dbt.rs` before M3 adds lineage routes.
