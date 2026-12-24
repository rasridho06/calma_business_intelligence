# What data engineers and small data teams need (as of 2026-12-24, outlook 2027)

Labels: **[I]** independent, **[V]** vendor-run or vendor-sponsored, **[calc]** computed by us on 2026-12-24 from published raw data. Treat all samples as non-random. GitHub +1 counts were read on 2026-12-24 and are not comparable across repositories.

## 1. What do 2025-2026 surveys say about pains, time and tool sprawl?

### Takeaway
The biggest pains are data quality, trust, unclear ownership, technical debt and too few people. Tool sprawl ranks low when practitioners are asked directly.

### Cited Findings
**Practical Data / Joe Reis, late 2025, n=1,101 [I]** — [survey](https://joereis.github.io/practical_data_data_eng_survey/llms.txt), [raw CSV](https://joereis.github.io/practical_data_data_eng_survey/data/survey.csv)
- Biggest bottleneck: technical debt 25%, leadership 21%, upstream requirements 19%, data quality 10%, **tool complexity 2.7%** (2.9% in companies under 50 people, n=174). [calc]
- **No orchestration or ad hoc: 20.5% overall, 23.0% under 50 people** (Airflow 20.7%, Dagster 11.5% there). [calc]
- Firefighting takes significant time for 26% overall and 19.5% under 50 people. Teams without orchestration barely differ (30% vs 25% overall; 20% vs 19% under 50). [calc]

**dbt Labs, Dec 2025-Feb 2026, n=363 [V]** — [report](https://www.getdbt.com/resources/state-of-analytics-engineering-2026)
- Poor data quality is the most frequently reported obstacle. Ambiguous ownership 41%; integrating sources 27% (down from 35%).
- 83% call trust in data important (66% in 2025). 71% worry about wrong data reaching stakeholders.

**Apache Airflow survey 2025, 5,818+ responses [I, hosted by vendor Astronomer]** — [post, 2026-01-22](https://airflow.apache.org/blog/airflow-survey-2025/), [raw CSV](https://airflow.apache.org/data/survey-responses/airflow-user-survey-responses-2025.csv.zip)
- Where 1-10 people work on data: 44% lack the people to run Airflow effectively, the top challenge (base 1,583; 38% overall). [calc]
- Improvement areas picked by that group (base 1,633): testing 25%, logging/monitoring/alerting 24%, **lineage 15%**, auth 10%. Overall: 26%, 28%, 20%, 11%. [calc; question wording inferred from the option list]

**Metabase community survey 2025, 339 rows [V, 58% use Metabase]** — [analysis, 2025-09-03](https://www.metabase.com/blog/metabase-community-data-stack-report-2025-key-analysis), [raw data](https://github.com/metabase/metabase-data-stack)
- Main trigger for changing the stack: growing complexity 40%, old tool did not scale 20%, self-serve demand 17%, cost 7% (base 215). [calc]

**Monte Carlo/Wakefield, March 2023, n=200 [V, old]** — [TDWI](https://tdwi.org/Articles/2023/05/04/Data-Downtime-Nearly-Doubled-Survey.aspx): 74% said stakeholders find data issues first all or most of the time; 68% needed four hours or more to detect them.

### Inferences
- A built-in scheduler answers the staffing gap and the nearly one quarter of small companies with no orchestration. It should not be sold as a cure for firefighting; the data shows no clear link.
- Alerts and tests map more directly to the top pain than lineage does.

### Gaps
- No independent 2025-2026 figure found for who detects failures first or time to detect.
- No survey isolates self-hosted PostgreSQL + ClickHouse + dbt teams.

## 2. What do practitioners say about all-in-one tools, and why do they reject them?

### Takeaway
People like fewer moving parts. They reject bundles that replace their editor, CI or orchestrator, cover each job shallowly, or lock them in. Evidence is anecdotal.

### Cited Findings
**In favour**
- "Sometimes, too many tools create more problems than they solve" — [Uncle Data, 21 May, year not shown](https://uncledata.substack.com/p/the-neo-monolith-in-data-engineering)
- A commenter was looking for a tool that accepts that dbt is "joined-at-the-hip" with ingestion — [HN, Dec 2024](https://news.ycombinator.com/item?id=42445320)

**Reasons to reject**
- **Lock-out:** "Replacing my IDE, ci/cd, or orchestration are 'dealbreakers', not 'features'" (about dbt Cloud) — [HN, Jan 2025](https://news.ycombinator.com/item?id=42707305)
- **Shallow and slow:** platforms "tend not to be exceptional at any part of that workflow and they tend to move slowly" — [O'Reilly, Aug 2020, old](https://www.oreilly.com/radar/why-best-of-breed-is-a-better-choice-than-all-in-one-platforms-for-data-science)
- **Migration and contract lock-in:** a Snowflake-to-Databricks move sold as "all in one" was called "wildly disruptive" — [HN, Apr 2026](https://news.ycombinator.com/item?id=47791418)
- **Missing connector:** launch threads asked why MySQL and ClickHouse were absent — [HN 2024](https://news.ycombinator.com/item?id=42446465), [HN 2024](https://news.ycombinator.com/item?id=39532599)
- **Blast radius:** a zero-day in Metabase Cloud exposed customer data; replies recommended self-hosting behind a VPN — [HN, Aug 2026](https://news.ycombinator.com/item?id=49206130)

**What users vote for**
- Metabase: subscription/alert timing [156, open since 2016](https://github.com/metabase/metabase/issues/3846); send alerts via API [102](https://github.com/metabase/metabase/issues/5772); Entra ID SSO [61](https://github.com/metabase/metabase/issues/5915); **draft/versioned dashboards [6](https://github.com/metabase/metabase/issues/31224)**; configuration export/import [82, closed](https://github.com/metabase/metabase/issues/6485).
- Redash: scheduled email reports is the top open request [115](https://github.com/getredash/redash/issues/14); query versioning [27](https://github.com/getredash/redash/issues/27).
- Dagster: auth and RBAC is the top open request [256](https://github.com/dagster-io/dagster/issues/2219); ClickHouse integration [79](https://github.com/dagster-io/dagster/issues/5465).

### Inferences
- Keep standard dbt projects, Git export and an API/CLI trigger, so users can adopt one part or leave.
- Git-like BI history sets the product apart, but it has few votes.

### Gaps
- **Reddit could not be read** (HTTP 403 and blocked in search), so r/dataengineering is missing.
- Kestra and Superset issues have too few votes to rank features.

## 3. Which sources are most requested?

### Takeaway
PostgreSQL first, then MySQL/MariaDB and SQL Server, then MongoDB. Evidence on SaaS sources (Google Sheets, HubSpot, Stripe, Shopify) is thin.

### Cited Findings
- Transactional databases in data teams of 1-7 people (n=220): **PostgreSQL 50%, MySQL 15%, SQL Server 14%, MongoDB 6%, MariaDB 4%, Oracle 3%** [V, calc] — [Metabase raw data](https://github.com/metabase/metabase-data-stack)
- Ingestion tools in that group (base 163): built in-house 28%, Airbyte 15%, Fivetran 13%. Main selection criteria: cost 22%, variety of integrations 19%, reliability 17% [V, calc] — same source
- Airbyte's most-voted source issues are mainly about depth in existing connectors: HubSpot [20](https://github.com/airbytehq/airbyte/issues/31509), Google Sheets [16](https://github.com/airbytehq/airbyte/issues/13700), Stripe updates [12](https://github.com/airbytehq/airbyte/issues/15509), Shopify [10](https://github.com/airbytehq/airbyte/issues/62031).

### Inferences
- Add MySQL/MariaDB, then SQL Server, then CSV/S3 files and Google Sheets. For the SaaS long tail, running an existing library such as dlt looks cheaper than writing connectors (untested).

### Gaps
- No public ranking of connectors by usage was found.

## 4. Column lineage, notebooks, streaming: used or only wanted?

### Takeaway
No reliable usage figure was found for column lineage or notebooks in small teams. Lineage has moderate demand, column lineage is a "nice to have", and streaming is a minority need.

### Cited Findings
- **Lineage:** 20% of Airflow respondents picked it as an improvement area, 15% in small data teams [calc, section 1]. Only 2 of 448 open answers in the Practical Data survey mention it (the question was not about features) [calc].
- **Column lineage:** one user named it as the draw of paid dbt Cloud — [HN, Jan 2025](https://news.ycombinator.com/item?id=42704836). Another wanted a *lineage diff between branches* during review — [HN, Apr 2026](https://news.ycombinator.com/item?id=47948027).
- **Notebooks:** 0 of 448 open answers mention them [calc]. An engineer complained about "doing things in notebooks and calling that production-ready" — [HN, Aug 2025](https://news.ycombinator.com/item?id=45068963).
- **Streaming:** event-driven is the main architecture trend for 7% overall and 13% under 50 people [calc, Practical Data].
- **CDC:** a user with a simple stack wanted it without Kafka — [HN, Mar 2025](https://news.ycombinator.com/item?id=43314387).
- **ML:** 26% of small Airflow teams use it for MLOps (base 1,567) [calc]. We found no demand signal for a model registry.

### Inferences
- Build table lineage as the base for impact analysis ("what breaks if I change this?"), including BI assets. Defer column lineage.
- Good incremental sync on a schedule probably covers most small teams before CDC (HYPOTHESIS, untested; check with user interviews).

### Gaps
- Column lineage and notebook usage is unmeasured in every source we opened.

## 5. How is demand for AI/MCP over a semantic layer developing?

### Takeaway
Demand is rising, and BI vendors already ship MCP servers. Requests are moving from basic access to permissions and review. Evidence is recent and partly vendor-driven.

### Cited Findings
- 82% of data professionals use AI at least daily [I, n=1,101, late 2025]. In March 2026 (n=194), 49% said **data modeling and semantic layers** will matter most in 2027; AI-native pipelines 23% [I] — [Reis](https://joereis.substack.com/p/ai-is-here-but-the-hard-parts-havent)
- Only 5% use canonical/semantic models as their main approach (7.5% under 50 people) [I, calc].
- Trust in AI query results averages 5.4 (answers up to 10) in data teams of 1-7 (base 163) [V, calc] — [Metabase raw data](https://github.com/metabase/metabase-data-stack)
- Metabase MCP requests gained votes fast: server [16, Sep 2025, closed](https://github.com/metabase/metabase/issues/63190), card editing [22, Mar 2026, closed](https://github.com/metabase/metabase/issues/71686), separate MCP permissions [13, Jun 2026, open](https://github.com/metabase/metabase/issues/76628).
- Lightdash (Sep-Dec 2026) is moving to governance: [submit for review over MCP](https://github.com/lightdash/lightdash/issues/29744), requested by a customer, and [usage analysis](https://github.com/lightdash/lightdash/issues/34504). Superset proposed MCP in [June 2025](https://github.com/apache/superset/issues/33870).
- Jeremiah Lowin describes the "median MCP user" as a non-developer who wants the company warehouse; security is "the Achilles heel" — [Pragmatic Engineer, Dec 2025](https://newsletter.pragmaticengineer.com/p/mcp-deepdive)
- **Contrary view:** "I'm not convinced semantic layers improve agent performance" — [HN, Sep 2026](https://news.ycombinator.com/item?id=49912950)

### Inferences
- Start with a **read-only MCP server** over published metrics, with existing roles and an audit log. Agent-made changes as reviewable commits come second. An embedded chat assistant looks less urgent.

### Gaps
- No independent survey measures MCP use by data teams.

## Ranked demand table

Ranking is our judgement from the evidence above, for teams of 1-10.

| # | Feature | Demand | Evidence | Basis |
|---|---|---|---|---|
| 1 | Scheduling / basic orchestration | Very high | Strong | 23% of small companies have none; 44% of small Airflow teams lack staff |
| 2 | Failure and freshness alerts | Very high | Medium-strong | 24-28% of Airflow users; Metabase 156 votes; quality is the top pain |
| 3 | Data quality tests (surface dbt tests first) | Very high | Strong for the pain, medium for the feature | dbt, Practical Data; testing 25-26% (Airflow) |
| 4 | Connectors: MySQL/MariaDB, SQL Server, files | High | Medium | Metabase raw data; HN |
| 5 | Read-only MCP over the semantic layer | High, rising | Medium | Reis pulse; Metabase, Lightdash, Superset activity |
| 6 | Scheduled report delivery | Medium-high | Medium | Top Redash request; Metabase votes (old) |
| 7 | Table lineage + impact analysis | Medium | Medium | Airflow 15-20%; few BI votes |
| 8 | SSO (OIDC) | Medium; can block larger buyers | Medium | Dagster 256, Metabase 61 votes |
| 9 | Branching and review of BI assets | Low-medium, rising with agents | Weak | 6 votes; Lightdash customer request |
| 10 | CDC / near-real-time | Low-medium | Medium | 7-13% event-driven trend |
| 11 | Column lineage | Low-medium | Weak | Anecdotes only |
| 12 | Data contracts | Low | Weak | 4 of 448 open answers; "contracts = use an API" |
| 13 | Embedded AI assistant | Unclear | Weak | Low trust in AI query results |
| 14 | Notebooks | Low | Weak | No demand signal found |
| 15 | ML model registry | Very low | Weak | No demand signal found |

Unranked: **preview before commit**. No external demand data found; judge it as a usability gap in the core workflow.
