# Calma

*Calma* means "light" in Quenya.

Calma is a self-hosted data and business intelligence platform that runs as a single application. Its aim is to give a team one place to connect data, transform it, and publish dashboards, with a record of every change.

It is an early-stage project.

## The story

Turning company data into decisions usually takes a chain of separate tools: one to move data, one to transform it, another to draw charts. When a number in a report changes, it is hard to tell who changed it and why.

The work started in July 2026 as [Lentera BI Platform](Lentera-BI-Platform-README.md), a Next.js prototype of that idea. An audit found that many of its important features were still simulated and its security was not fit for use. In December 2026 it was rebuilt from the ground up as Calma, in Rust, on one rule: no pretend features.

## What works today

| Area | Capability |
|---|---|
| Data sources | PostgreSQL, ClickHouse, and CSV/Parquet uploads |
| Querying | Read-only SQL console with guards against writes |
| Sync | PostgreSQL to ClickHouse, full or incremental |
| Scheduling | Cron schedules for syncs and dbt with retries; alerts to Slack and webhooks |
| Dashboards | BI studio, publishing, undo/redo, commit history, diff, blame, rollback |
| Lineage | Map from source tables to dashboards, with impact analysis (tables, not columns) |
| dbt and data quality | dbt projects, managed runs, data contract checks (**API only, no UI yet**) |

## What is planned

- A dbt view in the web app, and lineage for columns
- Notebooks and a machine learning model registry
- Streaming change data capture
- Branching and merging for team collaboration

See the [architecture roadmap](docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md).

## Quick start

Requires Rust and Node.js to build. Running dbt also needs Python (managed through `uv`).

```console
$ cd calma/web && npm ci && npm run build
$ cd .. && cargo build --release
$ ./target/release/calma serve
```

Open `http://localhost:8080` and create the first administrator with the bootstrap token printed in the terminal.

Configuration, production setup, and known limits are in [calma/README.md](calma/README.md).

## Repository layout

| Path | Contents |
|---|---|
| `calma/` | The Calma application (Rust workspace and web app) |
| `docs/` | Specifications and implementation plans |
| `lentera-bi-platform-source/` | The old prototype, kept for reference |

## License

Calma is licensed under [Apache-2.0](calma/LICENSE).
