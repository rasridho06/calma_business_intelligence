# CLAUDE.md

This file provides guidance to Claude Code (claude.ai/code) when working with code in this repository.

Calma is a self-hosted data and BI platform whose goal is that every ELT/ETL process, in any direction between OLTP and OLAP systems, is documented and tracked. Sync supports only PostgreSQL → ClickHouse so far; treat that as the current state, not the scope. It ships as one Rust binary that serves the API, the embedded React SPA, and the background workers. All live code is in `calma/`. `lentera-bi-platform-source/` is the retired Next.js prototype, kept only as a reference; nothing in `calma/` or CI uses it.

## Commands

The binary embeds `calma/web/dist` at compile time, so build the SPA before any Cargo command, and rebuild both after a web change.

```bash
cd calma/web && npm ci && npm run build      # typecheck + SPA build
npm run test:unit                            # pure TS logic; CI does NOT run this
cd .. && cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace && cargo audit
cargo build -p calma-cli && (cd web && npm run test:e2e)   # Playwright drives target/debug/calma, or $CALMA_BIN
```

Run the app: `cargo run -p calma-cli -- serve` (port 8080, prints a one-time bootstrap token to stdout).

Single tests, from `calma/`:

```bash
cargo test -p calma-sync --lib check_run_lease                          # unit test inside src/
cargo test -p calma-api --test m4_api_tests <name>                      # integration test
cargo test -p calma-sync --test m3_sync_tests -- --ignored <name>       # needs Docker
cd web && node --test --experimental-strip-types test/undoRedo.test.ts
cd web && npx playwright test -g "AC-10"                                # specs are serial and share state: run the whole file if a later test fails alone
```

`#[ignore]` tests start real PostgreSQL 16 and ClickHouse 24.8 containers and run in the CI `container-tests` job. They are the only coverage for real sync and dbt runs, so without Docker, report those paths as unverified until CI is green.

## Architecture

Crates depend downward: `calma-cli` → `calma-api` → {`calma-sync`, `calma-dbt`, `calma-scheduler`, `calma-bi`, `calma-auth`} → `calma-connector` → `calma-store` → `calma-core`. (`calma-dbt` also uses `calma-bi`; `calma-auth` and `calma-scheduler` skip `calma-connector`.)

- **Metadata store.** Everything lives in one SQLite file. `calma-store/src/traits.rs` defines one repository trait per domain, and `sqlite.rs` implements all of them. Migrations are embedded with `sqlx::migrate!`: add a new numbered file, and leave existing ones untouched because applied checksums are verified.
- **BI assets are only written through commits.** Datasets, metrics, charts, and dashboards have no CRUD write endpoints; every change goes through `POST /api/v1/commits` or a rollback. `routes/vcs.rs` validates the whole candidate tree under `lock_workspace_write()`, then `append_workspace_commit` stores content-addressed blobs and refreshes the HEAD tables. Any new write that could break an asset reference must hold the same lock.
- **HEAD versus published.** Editors read HEAD. Viewers read only the commit pinned by `dashboards.published_commit_id`. Anything that answers "what is affected?" must consider both.
- **Query plane.** User SQL passes `calma-connector/src/sqlguard.rs`, a fail-closed AST guard that also enforces each table's `is_queryable`, before it reaches a `ConnectorEngine`. Charts are compiled in `calma-bi/src/compiler.rs` and guarded again. Bind runtime values as engine parameters.
- **Workers.** `SyncWorker` and `DbtWorker` each poll their own SQLite queue (`sync_runs`, `dbt_runs`) with claim, heartbeat, and stale-run reaping. The two implementations are parallel copies, so a lease fix in one usually belongs in the other. Each worker runs one job at a time.
- **Scheduler.** `calma-scheduler` calculates when a schedule is due and only adds runs to the two queues. What happens next (order, retries, waiting) is decided by `advance_fire` in `calma-store/src/schedule.rs`, one transaction per step, so several processes can share one database. Retries depend on `sync_runs.error_class`: a new sync error needs the right `SyncError` variant. Tests pass the time to `tick(now)`.
- **Alerts.** `advance_fire` also creates the alert rows, in the same transaction (`calma-store/src/alerts.rs`). `AlertWorker` in `calma-scheduler/src/alerts.rs` sends them. All requests to a user-supplied URL go through `AlertSender`, which checks every resolved address and never puts the URL or a `reqwest` error into an error text.
- **Lineage.** `calma-bi/src/lineage.rs` builds the graph from stored metadata on each request; nothing is saved. Impact runs on HEAD and on one graph per published commit. A new kind of process or asset needs its nodes and edges there, or it is missing from the map.
- **SPA.** There is no router or state library: `App.tsx` switches tabs, and `api.ts` is the only HTTP client and holds the DTO types. BI Studio edits a local draft with undo/redo (`undoRedo.ts`) and sends the difference from HEAD as one commit.

## Conventions

- **Zero Simulation:** a feature works against real systems or fails with an explicit error. Return an error rather than mock data or a silent no-op.
- Codes such as `FR-10`, `AC-12`, and `EC-3` in comments and test names refer to `docs/superpowers/specs/`. Spec 01 means the `-v2` file. Numbering restarts in each spec.
- New features start from a spec there; CI runs `scripts/spec_validator.py --strict` on the approved ones.
- Role checks live in two places. `routes/mod.rs` groups routes under `guard_admin` or `guard_writer`, which reject before the body is parsed; handlers also call `require_role`. Routes open to viewers sit outside both groups and must return published-only data to them. API errors use `ApiError` with an `ErrorCode`.
- Pass upstream driver errors through `calma_connector::sanitize_error_with_secret` before logging, storing, or returning them.
- Tool and image versions are pinned in `calma/ci/versions.toml`, which is also compiled into the dbt runtime.
- Repository docs, UI text, and code are in English. Commits follow `type(scope): summary`, for example `fix(calma-dbt): …`.

For environment variables, deployment, sync semantics, and known limits, read `calma/README.md`.
