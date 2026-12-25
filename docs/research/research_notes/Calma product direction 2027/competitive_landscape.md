# Competitive landscape: self-hosted, all-in-one data platforms

Accessed 2026-12-24. "GH" = GitHub API data that day. Pages marked † were read through a summarising fetch tool, so re-check exact wording before quoting. Undated pages are marked (undated).

## 1. Who already bundles several layers, and what did they ship in 2026?

### Takeaway
Bundling is common, and most vendors are moving toward it. Bruin and Metabase are the closest threats: one goes from pipelines up to dashboards, the other from BI down into transforms. In the products checked, none was confirmed to ship sync + dbt + BI + versioning together, free, in one self-hosted binary.

### Cited Findings

| Product | Layers | Status and 2026 launches |
|---|---|---|
| Bruin | Ingest, SQL/Python, quality; dashboards via separate DAC | v0.11.867 on 2026-12-24, 1,834 stars — [GH](https://github.com/bruin-data/bruin). DAC (AGPL, created 2026-03-16) is a dashboard-as-code server with a semantic layer and embedded frontend — [GH](https://github.com/bruin-data/dac). CDC in July, ClickHouse SCD2 in September, dashboards in lineage on Dec 16 — [changelog†](https://getbruin.com/changelog/) |
| Metabase | BI, transforms, semantic layer, MCP | v66 on 2026-12-17: Git integration with worktrees, metric tests, data apps — [release†](https://www.metabase.com/releases/metabase-66) |
| Windmill | Orchestration, scripts, DuckLake pipelines, column lineage | v1.919.0 on 2026-12-24 — [GH](https://github.com/windmill-labs/windmill). Pipelines are still labelled alpha — [docs†](https://www.windmill.dev/docs/core_concepts/pipelines) (undated) |
| Kestra | Orchestration, AI | 2.0 on 2026-09-07, 2.1 on 2026-12-01 — [releases](https://github.com/kestra-io/kestra/releases) |
| dltHub | Ingest, transforms, orchestration, data apps | Paid managed platform at $10 per runtime hour; dlt is the open-source library — [pricing†](https://dlthub.com/pricing) (undated) |
| Rill | BI on ClickHouse/DuckDB | 0.93 on 2026-11-30 added AI-condition alerts — [notes†](https://docs.rilldata.com/notes) |
| Superset | BI | 6.1.0 on 2026-05-13; 7.0.0rc3 on 2026-11-19, no final 7.0 release listed — [releases](https://github.com/apache/superset/releases) |
| Evidence | BI as code | Evidence Core launched 2026-08-26, open source, Docker self-hosting — [blog†](https://evidence.dev/blog/evidence-core) |
| Duckle (new) | ETL on DuckDB, scheduler, web console, roles, audit trail | Created 2026-05-21, already 1,629 stars, MIT/Apache-2.0, labelled beta — [GH](https://github.com/slothflowlabs/duckle) |
| nao (new) | Agentic BI: chat, dashboards, data apps | v0.4.15 on 2026-12-16, 2,092 stars — [GH](https://github.com/getnao/nao) |

- Also active (GH, Nov-Dec 2026 releases): [Dagster 1.13.35](https://github.com/dagster-io/dagster), [Lightdash 3.554.0](https://github.com/lightdash/lightdash), [Sling 1.6.10](https://github.com/slingdata-io/sling-cli), [Meltano 4.5.0](https://github.com/meltano/meltano), [SQLMesh 0.237.0](https://github.com/SQLMesh/sqlmesh). [Mage](https://github.com/mage-ai/mage-ai/releases) slowed: no release between January and October.
- Mostly hosted: Definite sells on-prem on Enterprise only ([pricing†](https://www.definite.app/pricing)); Keboola's page mentions VPC but no self-hosting ([pricing†](https://www.keboola.com/pricing)). Both undated.

### Inferences
- "All-in-one" alone is not a distinguishing claim.
- Duckle reached this scope in seven months, which shows how quickly a rival can appear.

### Gaps
- No usage or retention data was found; stars are a weak proxy.

## 2. What sits behind a paid licence when self-hosted?

### Takeaway
SSO, fine-grained permissions and audit are the usual paywall. Metabase, Kestra and Bruin also charge for lineage, and Metabase charges for Git. That is the clearest opening for an Apache-2.0 product.

### Cited Findings

| Product (open licence) | Paid when self-hosted | Free |
|---|---|---|
| Metabase (AGPL) | Row/column permissions, SAML/OIDC, Git sync, dependency graph, usage analytics. Pro is $575/month + $12/user; Enterprise from $20k/year | Basic transforms, email/Slack alerts, MCP — [pricing†](https://www.metabase.com/pricing/) (copy dated 2026-11-09) |
| Lightdash (MIT core) | AI agents, MCP, embedding, custom roles, service accounts, SCIM, enterprise SSO, pre-aggregates | Core BI — [docs source](https://github.com/lightdash/mintlify-docs/blob/main/self-host/enterprise-features.mdx) (undated) |
| Kestra (Apache-2.0) | SSO, RBAC, audit logs, assets/lineage, apps | Basic auth, AI Copilot, MCP — [docs†](https://kestra.io/docs/oss-vs-paid) (undated) |
| Windmill (AGPL + proprietary) | Audit logs, critical alerts, SAML/SCIM, transactional data tests; from $120/month | SSO for 10 users, Git sync for 2 users — [pricing†](https://www.windmill.dev/pricing) (undated) |
| Dagster (Apache-2.0) | Asset catalog, alerts, health and insights are labelled Dagster+ | Asset lineage — [docs†](https://dagster.io/docs/getting-started/concepts) (undated) |
| Sling (GPL-3.0 CLI) | Scheduling and alerting from $99/month; CDC and platform self-hosting $249/month | Core replication — [pricing†](https://slingdata.io/pricing) (undated) |
| Bruin (Apache-2.0 CLI) | Interactive lineage view is in Bruin Cloud | Dependency graph in CLI — [lineage page†](https://getbruin.com/product/lineage/) (undated) |
| Airbyte (ELv2) | RBAC on Pro and Enterprise Flex, custom quotes — [pricing†](https://airbyte.com/pricing) (undated) | Core connectors; ELv2 bars offering it as a managed service — [licence](https://github.com/airbytehq/airbyte/blob/master/LICENSE) |

### Inferences
- RECOMMENDATION (basis: table above): keep lineage, alerts, audit and Git export in the free core. Competitors would have to give up paid features to match it.
- Basic alerts, MCP and limited SSO are free in several products, so adding them only reaches parity.

### Gaps
- Kestra's table groups "apps, approvals, dashboards" as paid; whether basic dashboards are free is unverified.
- Which features Rill keeps for its cloud was not confirmed.
- Airbyte may have stopped selling Self-Managed Enterprise (one search result, unverified; the pricing page omits the tier).

## 3. Which 2025-2026 consolidation changes the opportunity?

### Takeaway
dbt now belongs to an ingestion vendor, but its Rust engine became Apache-2.0. ClickHouse now owns the main Postgres-to-ClickHouse path. The first helps a single-binary product; the second removes sync as a selling point.

### Cited Findings
- Fivetran and dbt Labs closed their all-stock merger on 2026-06-01 (announced 2025-10-13) — [press release†](https://www.fivetran.com/de/press/fivetran-dbt-labs-complete-merger-to-create-the-data-infrastructure-for-trusted-ai-agents).
- dbt 2.0.0 shipped 2026-09-14, with a new ClickHouse driver — [release](https://github.com/dbt-labs/dbt/releases/tag/v2.0.0). It is a Rust rewrite, Apache-2.0, distributed as a self-contained binary with no Python runtime — [README](https://github.com/dbt-labs/dbt).
- The full "dbt" distribution stays proprietary and holds extras such as SQL comprehension. "dbt OSS" is the Apache build. Core 1.13 is the last 1.x minor, with critical fixes expected for 3-5 years — [licence FAQ†](https://www.getdbt.com/licenses-faq) (undated).
- SQLMesh is now a Linux Foundation project — [README](https://github.com/SQLMesh/sqlmesh).
- ClickHouse acquired Langfuse (January), RunReveal (September) and Xata (announced November 9), and its managed Postgres is generally available. The announcement mentions no BI, dbt or lineage — [blog†](https://clickhouse.com/blog/clickhouse-unifies-enterprise-ai-data-stack.md).
- PeerDB changed its licence to AGPLv3 on 2026-01-13 — [PR 3843](https://github.com/PeerDB-io/peerdb/pull/3843). Its README badge still says ELv2.
- Bruin's ingestr is under the Functional Source License, which bars competing use — [licence](https://github.com/bruin-data/ingestr).

### Inferences
- HYPOTHESIS (untested): replacing Python dbt-core with dbt OSS v2 would remove the Python dependency. Test by running the existing dbt container tests against v2 on ClickHouse. The driver is new, so parity is not assured.
- Review licences before embedding PeerDB (AGPL) or ingestr (FSL).

### Gaps
- SQLMesh's long-term funding and fit with dbt: nothing found.

## 4. Is PostgreSQL to ClickHouse sync a commodity?

### Takeaway
Yes. A free, ClickHouse-owned CDC engine exists, and batch or incremental copying is available from several CLIs. The remaining gap is operational simplicity.

### Cited Findings
- PeerDB offers CDC with parallel initial load, schema changes and TOAST handling, and claims freshness of tens of seconds (vendor claim). It is narrowing to ClickHouse and Postgres targets, while its **query-based and XMIN modes are deprecated** in favour of CDC — [README](https://github.com/PeerDB-io/peerdb).
- Self-hosting PeerDB is heavy: its compose file defines 10 services, including Temporal, a catalog database and MinIO — [docker-compose.yml](https://github.com/PeerDB-io/peerdb/blob/main/docker-compose.yml).
- ClickHouse published an open-source Postgres + ClickHouse + PeerDB + pg_clickhouse stack on 2026-01-23, and concedes that operating replication pipelines often becomes a limiting factor — [blog†](https://clickhouse.com/blog/postgres-clickhouse-oss).
- Sling is a single Go binary that supports both databases — [README](https://github.com/slingdata-io/sling-cli). CDC costs $249/month — [pricing†](https://slingdata.io/pricing).
- ClickHouse's built-in MaterializedPostgreSQL engine is still experimental and unsupported in ClickHouse Cloud — [docs†](https://clickhouse.com/docs/engines/database-engines/materialized-postgresql) (undated).

### Inferences
- RECOMMENDATION (basis: findings above): do not compete on CDC throughput in 2027. Make scheduled incremental sync reliable (deletes, schema drift, reconciliation), and let users bring PeerDB tables in as lineage sources.
- PeerDB's retreat from cursor-based sync leaves a small niche: users who cannot enable logical replication.

### Gaps
- No independent 2026 benchmark was found, and none of these tools was run.

## 5. Where is differentiation credible, and what weakens it?

### Takeaway
No single feature is unique. The defensible claim is the combination: commit-level versioning plus free sync-to-published-dashboard lineage in one small Apache-2.0 deployment. The window is narrowing.

### Cited Findings

**Single binary (weak alone)**
- Sling, dbt v2 and DAC all ship as binaries, and DAC embeds its web frontend but calls the Bruin CLI for queries — [Sling](https://github.com/slingdata-io/sling-cli), [dbt](https://github.com/dbt-labs/dbt), [DAC](https://github.com/bruin-data/dac).

**End-to-end lineage (strongest gap, but contested)**
- Weakens: Bruin advertises lineage "from the ingestion source, through every model, to the dashboard", with the interactive view in Bruin Cloud — [page†](https://getbruin.com/product/lineage/).
- Weakens: Metabase covers raw tables through transforms to dashboards, on Pro and Enterprise. Upstream ingestion and dbt are not mentioned — [page†](https://www.metabase.com/features/data-lineage).

**Versioned BI assets (basic history is now table stakes)**
- Weakens: Superset 7.0 (release candidate) turns version history **on by default** for charts, dashboards and datasets, with restore and 30-day default retention — [UPDATING.md](https://github.com/apache/superset/blob/7.0.0rc3/UPDATING.md).
- Weakens: Metabase keeps 15 versions per item with revert, including transforms — [docs source](https://github.com/metabase/metabase/blob/master/docs/exploration-and-organization/history.md).
- Weakens: Lightdash rolls a dashboard back together with the charts saved in it — [docs source](https://github.com/lightdash/mintlify-docs/blob/main/explore/version-history.mdx).
- Weakens: Bruin Cloud restores earlier dashboard versions into a draft — [changelog†](https://getbruin.com/changelog/2026-w36/).
- Still distinct: these histories are described per item. Atomic workspace commits across datasets, metrics and dashboards resemble Metabase's paid Git integration, not the free tiers.

### Inferences
Realistic 12-month targets for one developer (RECOMMENDATION, basis: sections 2-5):

1. **Win:** free impact analysis across sync, dbt, dataset, metric and published dashboard, checked before a commit. It builds on the product's commit model and published-version pinning.
2. **Win:** unlimited workspace-level history with diff and blame, plus Git export.
3. **Reach parity:** scheduler, failure alerts, basic OIDC, read-only MCP. Without a scheduler the all-in-one claim is weak against every orchestrator above.
4. **Avoid:** connector breadth, CDC engine, notebooks, a general orchestrator, an in-house AI analyst.

- HYPOTHESIS (untested): the best first users are small teams already on Postgres + ClickHouse who find Metabase Pro too costly and PeerDB + dbt + BI too heavy. Test with 5-10 interviews before building past item 1.
- Main risk: Metabase or Bruin could move lineage or Git into a free tier, which would erase items 1 and 2 quickly.

### Gaps
- Not checked: OpenMetadata, DataHub and other catalogs that may add free cross-tool lineage to an assembled stack. This could weaken item 1.
- Whether Bruin Cloud can be self-hosted was not stated on the pages opened.
