# Track every process first, then widen the directions

> **Revised 2026-12-24 after the owner's decision.** Calma is not limited to PostgreSQL → ClickHouse. It covers ELT/ETL in any direction between OLTP and OLAP systems, and its focus is that every process is documented and tracked. The approved roadmap already said `OLTP↔OLAP` (`docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md`, section 2 and decision Q3); the first version of this report wrongly took its scope from the one direction the code supports today (`calma/crates/calma-api/src/routes/sync_pipelines.rs:759-784`). The order below is the owner's. The research was done for the narrower scope, and no new sources were consulted for this revision.

In 2027 Calma should first keep a complete record of every ELT/ETL process, then run those processes unattended, then support every direction, and then add databases. That means supported dependencies, draft preview and process tracking in Q1; a scheduler, alerts and table lineage in Q2; sync in any direction between PostgreSQL and ClickHouse, with the dbt screens, in Q3; and further databases, MySQL first, in Q4. Tracking comes first because every later direction and schedule adds runs that need a record, and today deleting a pipeline deletes its run history. The cost is that scheduling, the strongest need in the research, moves from Q1 to Q2. Two pinned dependencies, dbt-core 1.11.6 and ClickHouse 24.8, are already out of support, so that work still opens the year. CDC, notebooks, model registry, branching and a general DAG leave the 2027 plan. Nobody has yet interviewed a future Calma user.

**How to read this report.** Linked statements and file references are facts as of 2026-12-24. *Inference* marks our reasoning. *HYPOTHESIS* marks an untested claim. Evidence strength rates the support for doing the item, not the chance that it succeeds. Quarters show sequence, not effort: no work was estimated. If a quarter overruns, keep the order.

## The priority table

| ID | Item | Quarter | Why | Evidence strength | Exit condition |
|---|---|---|---|---|---|
| R1 | Supported base: dbt-core 1.12.x, ClickHouse 26.8 LTS | Q1 | Both pins are unsupported | **Strong** (vendor pages, repo) | All container tests pass on the new pins, including `Date` and offline install cases |
| R2 | Lock down CI | Q1 | Every action uses a movable tag; such tags were hijacked in 2026 | **Strong** (advisory, repo) | Actions locked, `permissions` read-only, CI green |
| R3 | Draft preview for datasets and charts | Q1 | Users must commit before they can see a result | **Strong** for the gap (repo); **none** for external demand | An uncommitted draft renders through the same guard and caps, and stores nothing |
| R9 | Process tracking: description, owner, full change history, runs that survive deletion, Activity screen | Q1 | The owner's stated focus; today updates record two fields and deletion erases runs | **Strong** that the gap exists (repo, schema test); external demand not researched | Spec 01B is met: no change or run is lost, and both can be seen in the product |
| R4 | Scheduler: syncs, then at most one dbt run | Q2 | Top-ranked need; Calma has none | **Strong** that the gap exists; adoption untested | One fire per scheduled time across restart, clock and DST tests |
| R5 | Failure and freshness alerts | Q2 | An unattended scheduler can fail unseen | **Medium-strong** | Every terminal path, including a lost worker, sends one alert; SSRF tests pass |
| R7 | Table lineage and impact before commit | Q2 | Part of the record: where data comes from and what a change affects; also the clearest gap in the products checked | **Medium** for demand; **medium** for the gap | Impact covers HEAD and published commits; the catalog check below is done |
| R10 | Sync in any direction between PostgreSQL and ClickHouse, including the same type on both sides | Q3 | The approved scope is `OLTP↔OLAP`; only one of four directions exists | **Strong** that the gap exists (repo); demand per direction not researched | All four directions pass the same real-container tests |
| R6 | dbt and contract screens, with test results | Q3 | dbt works only through the API today | **Strong** for the pain, **medium** for the feature | A user can run dbt and find a failing test without the API |
| R11 | More databases, MySQL first | Q4 | Extends every direction once the core holds | **Medium** | Order confirmed by at least five interviews |

R8, the open choice between MCP, MySQL and Git export, is withdrawn: MySQL became R11, and the other two leave the 2027 plan.

In addition, plan one joint Arrow, DataFusion and sqlparser upgrade per quarter.

## Rivals already bundle the stack, but charge for the links

"All-in-one" does not distinguish Calma. Bruin covers ingestion, SQL and quality, and added a separate [dashboard server with a semantic layer](https://github.com/bruin-data/dac) in 2026. Metabase is moving down from BI into transforms, with [Git worktrees and metric tests](https://www.metabase.com/releases/metabase-66) in version 66. [Duckle](https://github.com/slothflowlabs/duckle) assembled ETL, a scheduler and a web console within seven months. In the products checked, none was confirmed to offer sync, dbt, BI and versioning together, free, in one self-hosted binary. That is a limited search, not proof.

The opening lies in what others put behind a licence:

| Product | Paid when self-hosted | Already free |
|---|---|---|
| [Metabase](https://www.metabase.com/pricing/) | Git sync, dependency graph, OIDC/SAML; Pro starts at **$575/month** | MCP, email and Slack alerts |
| [Kestra](https://kestra.io/docs/oss-vs-paid) | SSO, RBAC, audit logs, lineage | MCP, basic auth |
| [Bruin](https://getbruin.com/product/lineage/) | Interactive lineage view (Bruin Cloud) | Dependency graph in the CLI |
| [Dagster](https://dagster.io/docs/getting-started/concepts) | Alerts, catalog | Asset lineage |

ClickHouse owns PeerDB, a [free CDC engine](https://github.com/PeerDB-io/peerdb), so PostgreSQL-to-ClickHouse sync is a commodity; PeerDB's [ten-service compose file](https://github.com/PeerDB-io/peerdb/blob/main/docker-compose.yml) leaves room only on simplicity. Basic BI history is becoming standard too: the Superset 7.0 release candidate turns [version history on by default](https://github.com/apache/superset/blob/7.0.0rc3/UPDATING.md). Calma's remaining distinction there is the atomic workspace commit across datasets, metrics and dashboards.

*Inference:* the defensible position is the combination of workspace commits and free lineage from sync to published dashboard. It is fragile, because Metabase or Bruin could make either feature free.

These findings rest on product pages, many undated and read through a summarising tool. No rival was installed, and no usage data was found.

## Outside evidence favours unattended runs; the owner puts tracking first

In a survey of 1,101 practitioners, **23% of those in companies under 50 people** reported no orchestration or only ad hoc runs ([raw data](https://joereis.github.io/practical_data_data_eng_survey/data/survey.csv), our calculation). Among Airflow users whose data team has 1–10 people, **44% said they lack the staff to run Airflow well**, and 24% wanted better logging, monitoring or alerting, against 15% for lineage ([raw data](https://airflow.apache.org/data/survey-responses/airflow-user-survey-responses-2025.csv.zip), our calculation). Data quality was the top obstacle in [dbt Labs' vendor-run survey](https://www.getdbt.com/resources/state-of-analytics-engineering-2026).

Three limits matter. The samples are not random. No survey isolates self-hosted PostgreSQL + ClickHouse + dbt teams. And teams without orchestration reported barely more firefighting than others (20% against 19% under 50 people), so do not claim that a scheduler reduces incidents.

### The order follows the product's purpose

The competitive notes put lineage first; the needs notes rank it seventh, and process tracking was not studied as a need of its own. They answer different questions. *Inference:* demand rankings show what would stop a team from adopting Calma, and competitor gaps show why it would choose Calma over an assembled stack. Lineage has little value in a tool that cannot run overnight, and parity features alone give no reason to switch.

**DECISION (owner, 2026-12-24):** ship tracking (R9) first, then scheduling, alerts and lineage (R4, R5, R7), then directions (R10) and databases (R11). This puts the product's purpose ahead of the survey ranking, which is a deliberate choice and not a research finding. MCP is already free in Metabase and Kestra, so it would only reach parity. MySQL is used by 15% of small data teams against 50% for PostgreSQL in [Metabase's vendor data](https://github.com/metabase/metabase-data-stack), so it widens reach without deepening the current use case.

BI versioning gets the opposite treatment. Demand for it is weak: Metabase's request for draft or versioned dashboards has [6 votes](https://github.com/metabase/metabase/issues/31224), against [156 for alert timing](https://github.com/metabase/metabase/issues/3846). Calma has already built it, so use the commit step to show impact analysis, but add no branching in 2027.

### Spec 02 M3 should be split

Spec 02 M3 bundles three things of unequal value. **RECOMMENDATION (basis: `docs/superpowers/specs/2026-12-22-calma-spec-02-dbt-lineage.md`, FR-10, FR-11, FR-14, FR-15):** amend it into M3a, the dbt and contract screens (R6); M3b, table lineage and impact analysis (R7), which now comes first; and M3c, column lineage, deferred. Evidence for column lineage in small teams is [anecdotal](https://news.ycombinator.com/item?id=42704836). Until M3a arrives in Q3, the Activity screen of Spec 01B shows dbt runs, their results and errors, but cannot start them.

## Two pins have expired, and four dates shape 2027

| Date | Event | Action |
|---|---|---|
| Passed | [All ClickHouse 24.x unsupported](https://github.com/ClickHouse/ClickHouse/blob/master/SECURITY.md) | R1 |
| 2026-12-18 | [dbt-core 1.11 support ended](https://docs.getdbt.com/docs/dbt-versions/core) | R1 |
| 2027-03-26 | [ClickHouse 26.3 LTS ends](https://endoflife.date/api/clickhouse.json) (secondary source) | Skip 26.3 as the main target |
| **2027-07-15** | [dbt-core 1.12 support ends](https://docs.getdbt.com/docs/dbt-versions/core) | Move to 1.13 in Q2 if it has shipped and both adapters pass |
| **2027-08-27** | [ClickHouse 26.8 LTS ends](https://endoflife.date/api/clickhouse.json) (secondary source) | Choose the next LTS in Q3 |
| **2027-12-11** | [EU Cyber Resilience Act main duties apply](https://digital-strategy.ec.europa.eu/en/policies/cyber-resilience-act) | Decide by end of Q2 whether Calma will ever be sold |

### ClickHouse: move to 26.8, and test dates first

ClickHouse 26.2 began writing `Date` to Arrow as `date32`, and 26.8 removed the old Arrow implementation ([changelog](https://github.com/ClickHouse/ClickHouse/blob/master/CHANGELOG.md)). *HYPOTHESIS (untested):* a `Date` column that Calma now shows as a day number will become a date string. Run the same query on 24.8 and 26.8 before changing the pin. Then test `Decimal`, `UUID` and nullable round trips, `FINAL` with `is_deleted`, and `EXCHANGE TABLES`, which full-snapshot sync depends on.

### dbt: one position for 2027

**RECOMMENDATION: run the Python dbt-core 1.x line throughout 2027. Do not ship, bundle or default to dbt v2.** The v2 source is Apache-2.0, but the package names matter: on PyPI, [`dbt`](https://pypi.org/project/dbt/) is marked proprietary and [`dbt-oss`](https://pypi.org/project/dbt-oss/) is Apache-2.0. The v2 [platform list](https://docs.getdbt.com/docs/supported-data-platforms) shows ClickHouse as beta and does not mention PostgreSQL. No page says outright that PostgreSQL is unsupported, but Calma needs both, so v2 is not a safe replacement today. The [licence FAQ](https://www.getdbt.com/licenses-faq) says 1.13 will be the last 1.x minor and expects critical support to run "several (3-5) years", without a fixed end date.

**Revisit when all three are true:** `dbt-oss` lists PostgreSQL and a generally available ClickHouse adapter; Calma's real-container dbt tests pass on it; and it installs offline, because v2 [downloads its drivers on first run](https://docs.getdbt.com/docs/dbt-versions/dbt-upgrade/upgrading-to-v2.md). Also revisit if dbt Labs sets an end date for v1. Meanwhile, add a v2-generated manifest to the parser tests.

The 1.12 upgrade has a trap. dbt-core 1.12.8 [requires `dbt-core-experimental-parser`](https://pypi.org/pypi/dbt-core/json). The newest release of that package is published only as a source archive whose build step [downloads a platform wheel from GitHub](https://pypi.org/project/dbt-core-experimental-parser/) (archive inspected for this report). *Inference:* an air-gapped install that copies only the PyPI files will fail, so the wheelhouse needs the prebuilt wheel. Dependency resolution for 1.12.8 with dbt-postgres 1.11.0 and dbt-clickhouse 1.10.4 succeeded; installation and runtime behaviour are untested.

### Supply chain and compliance

In March 2026 attackers force-pushed [76 of 77 `trivy-action` tags](https://github.com/aquasecurity/trivy/security/advisories/GHSA-69fq-xp46-6x23). Calma's `.github/workflows/ci.yml` refers to every action by tag or branch and sets no `permissions`. GitHub's free [Actions lockfiles](https://blog.github.com/changelog/2026-10-28-github-actions-workflow-lockfiles-are-generally-available/) address the first problem.

The Cyber Resilience Act appears not to cover free, unmonetised software from an individual, according to a [law firm's summary of Commission guidance](https://www.orrick.com/en/Insights/2026/09/EU-Cyber-Resilience-Act-New-Guidance-Clarifies-Scope-Reporting). A paid edition would change that. The guidance itself could not be read; this is not legal advice.

## Each quarter ends with something usable

### Q1, January to March: a complete record

R1 and R2 come first, because the scheduler would otherwise be tested on versions about to be replaced. In each joint crate upgrade, rerun every SQL guard rejection test, since the guard depends on sqlparser's syntax tree.

**Draft preview (R3).** Preview handlers read only committed assets (`calma/crates/calma-api/src/routes/workspace.rs:485`, `:562`). Add one endpoint, for admins and editors, that takes the draft in the request body and uses the existing guard, compiler and caps. It must authorise the *submitted* SQL: Superset had a flaw in which overwriting a dataset's SQL [bypassed the access check](https://openwall.com/lists/oss-security/2026/02/24/6). Whether abandoning a request also stops the database query is unverified.

**Process tracking (R9).** Spec 01B adds a description and an owner to every sync pipeline and dbt project, records each changed field before and after, keeps runs after deletion, and shows all of it on one Activity screen. A schema test on 2026-12-24 found a trap: rebuilding `sync_pipelines` in a normal migration deletes every run, so the spec hides deleted objects instead.

### Q2, April to June: processes run alone, and their effects are visible

**Scheduler (R4).** Write a narrow Spec 03: a cron schedule runs N syncs, then at most one dbt run once all of them succeed. Proposed defaults are to run only the newest missed time, skip overlaps and record them, and require a named time zone. A unique `(schedule_id, scheduled_for)` row, inserted in the same transaction as the queued run, prevents double firing; [Solid Queue](https://github.com/rails/solid_queue) uses this pattern. Both enqueue functions open their own transaction (`calma/crates/calma-store/src/sqlite.rs:1015`, `:3196`), so refactor them first. Retry only transient failures; whether current error types separate those cleanly is unverified.

A scheduled `full_snapshot` also covers source deletes, which incremental sync does not propagate (`calma/README.md`, section 8b). *HYPOTHESIS (untested):* for most small teams this is enough without CDC. Ask in the interviews.

**Time zones: use `croner` 5 on `jiff`.** The notes disagreed; maintenance decides it. The maintainer confirmed that chrono-tz [will no longer follow time-zone rule changes](https://github.com/chronotope/chrono/issues/1768), so schedules could fire at the wrong hour after a government changes its rules. The cost is a second time type; keep it inside the scheduler module and store UTC. The design note did not test the jiff backend. A spot check for this report ran croner 5.1.2 with jiff 1.1.1 on 2027 transitions:

| Expression | Result with jiff | Matches chrono result in the notes |
|---|---|---|
| `30 2 * * *`, New York spring gap | Runs at 03:00 | Yes |
| `30 1 * * *`, New York repeated hour | Runs once, first occurrence | Yes |
| `*/30 2 * * *`, New York spring gap | No run that day | Yes |
| `0 0 * * *`, London, both changes | Once per day | Not compared |

This was a scratch program, not a repository test (2026-12-24). **Before the scheduler is built,** turn these rows into golden tests, pin croner exactly (it has had [two major versions since August](https://crates.io/crates/croner)), and test a container with no system time-zone files. Decide whether a schedule that skips a day, as in row three, should show a warning.

**Alerts (R5).** Record the alert in the transaction that ends the run, then deliver it separately. Cover both stale-run reapers (`sqlite.rs:1144`, `:3644`), or lost workers will fail silently. Start with a signed webhook and Slack, and send on first failure, recovery and a daily reminder. Do not reuse the connector host check: it allows every host when no allowlist is set (`calma/crates/calma-connector/src/allowlist.rs:29`). Webhook SSRF was a real 2026 flaw, for example in [MLflow](https://api.osv.dev/v1/vulns/CVE-2026-64849). A stopped Calma cannot report itself, so document an external health check.

Q2 also carries the dbt 1.13 decision, the commercial decision, and two checks: **five to ten interviews** with teams that move data between several databases, and a hands-on catalog comparison.

**Lineage and impact (R7).** Trace source table, sync, dbt model, dataset, metric, chart and dashboard, and warn before a commit that would affect a published dashboard. Impact must cover both HEAD and each pinned `published_commit_id`. Keep it in the free core. Do the catalog comparison before starting.

### Q3, July to September: every direction

**Any direction (R10).** The sync engine is written for one pair: the reader, the type mapping and the writer are specific to PostgreSQL and ClickHouse (`calma/crates/calma-sync/src/pg_reader.rs`, `types.rs`, `clickhouse_writer.rs`), and there is no common interface between them. The spec must therefore define a reader, a writer and a neutral type mapping before it adds a direction. *HYPOTHESIS (untested):* Arrow batches, which the engine already uses between reader and writer, are a sufficient common format. Writing to PostgreSQL needs its own rules for upserts, deletes and load on a live application database.

**dbt screens (R6)** follow, as M3a.

### Q4, October to December: more databases

**MySQL first (R11).** It is the most common missing source in the evidence found: 15% of small data teams use it, against 50% for PostgreSQL (Metabase's vendor data, above). Interviews in Q2 should confirm it and name the next one.

**A read-only MCP server** leaves the 2027 plan but keeps its design notes. Requests for MCP are [recent and rising](https://github.com/metabase/metabase/issues/71686), but no independent survey measures its use by data teams. Expose four tools over published metrics, with no SQL tool, over stdio and off by default. Read-only access does not prevent leaks: stored text can [steer an agent into disclosing rows](https://supabase.com/blog/defense-in-depth-mcp).

## Not doing in 2027

Several of these are in the approved roadmap (`docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md`), which should be updated to match.

| Item | Roadmap | Reason | Reconsider if |
|---|---|---|---|
| Streaming CDC | Spec 05 | PeerDB is free; event-driven is the main trend for only 13% of small companies (survey above) | Interviews show scheduled sync is too slow |
| Notebooks, model registry | Spec 04 | No demand signal found; usage unmeasured | Several users ask unprompted |
| General DAG, backfill | Spec 03 scope | The two-stage schedule covers the known case | Users need a third stage or partial reruns |
| Branches, merge requests | Spec 06 | Weak demand | Agents begin proposing changes |
| Column lineage | Spec 02 FR-11 | Anecdotal demand | Table lineage is used and found too coarse |
| dbt v2 | Not planned | PostgreSQL not listed, ClickHouse beta | The trigger above is met |
| Read-only MCP server, Git export | Git export in Spec 06 | Directions and databases come first | Interviews ask for either one |
| Embedded AI assistant, SaaS connectors | Not planned | Weak demand evidence; rivals are far ahead on breadth | Interviews say otherwise |

## Open questions

| Question | Why it matters | How to settle it |
|---|---|---|
| **Do OpenMetadata or DataHub already give free sync-to-dashboard lineage?** Neither was checked. | If they cover dbt, ClickHouse and a BI tool well, Calma's case shrinks to simplicity and the pre-commit check | Before R7 starts, install each beside dbt and Metabase, rename one source column, and compare |
| Who will use Calma? | Every demand figure is a proxy. *HYPOTHESIS (untested):* small teams that move data between several databases and cannot say what runs, who changed it, or what depends on it | Interviews in Q2; if fewer than half describe that problem unprompted, reopen the order |
| Which directions and databases matter most? | Orders the work in R10 and R11; not researched | Ask in the same interviews |
| Does the product work on dbt 1.12 and ClickHouse 26.8? | R1 and everything after it | Container tests |
| Can a clock jump over 30 seconds reap a healthy run? *HYPOTHESIS (untested)* | Scheduler reliability | Test with an injected clock |
| Will Calma ever be sold? | Decides Cyber Resilience Act duties | Owner decision, with legal advice |

## Conclusion

The steps of this plan reinforce each other. *Inference:* once syncs, dbt runs and dashboards share one record of what ran and when, impact analysis can show both what a change would break and whether that asset is healthy now. Calma's single metadata store makes that connection natural.

For one developer, the largest risk is scope. Draft preview (01A), process tracking (01B) and the narrow Spec 03 are written and wait for approval. Still to be written are the R1 upgrade, the Spec 02 amendment, and the spec for any-direction sync.
