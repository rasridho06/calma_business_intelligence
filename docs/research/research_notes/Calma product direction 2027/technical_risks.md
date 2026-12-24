# Technical, dependency, and compliance risks, December 2026 to end of 2027

All sources were opened on 2026-12-24. "Repo" means a local file or command checked that day. Recommendations are inferences from the cited facts; none has been tested in this codebase unless stated.

## Dated risk table

| # | Item | Current state | Deadline or trigger | Impact | Recommended action |
|---|---|---|---|---|---|
| 1 | ClickHouse 24.8 | No security updates (all 24.x) | Already passed | High | Move the test image to 26.8 LTS; test 26.3 too while supported |
| 2 | dbt-core 1.11.6 | Support window closed | 2026-12-18, passed | High | Move to 1.12.x with dbt-postgres 1.11.0 and dbt-clickhouse 1.10.4 |
| 3 | dbt-core 1.12 | Active support | 2027-07-15 | Medium | Plan a 1.13 or v2 decision in Q2 2027 |
| 4 | dbt v2 adapters | ClickHouse beta; PostgreSQL not listed | ClickHouse GA (no date) | High if v1 is dropped | Stay on v1; do not make v2 the default |
| 5 | chrono, chrono-tz | Unmaintained; time-zone data frozen | Now; before scheduler work | Medium now, high for a scheduler | Build the scheduler on jiff |
| 6 | Arrow, DataFusion, sqlparser | Frequent breaking releases | Arrow 61 Jan 2027, 62 Apr 2027 | Medium, recurring | Schedule one joint upgrade per quarter |
| 7 | CI actions referenced by tag | Repo: every `uses:` is a tag or branch | Now | High | Lock to commits; add least-privilege `permissions` |
| 8 | ClickHouse 26.8 LTS | Supported | 2027-08-27 | Medium | Plan the next LTS in mid-2027 |
| 9 | EU Cyber Resilience Act | Reporting live; main duties pending | 2027-12-11 | Low while unmonetised, high if sold | Decide the commercial model before Q3 2027 |
| 10 | PostgreSQL 16 | Supported | 2028-11-09 | Low | Keep; add 18 or 19 to tests |

## dbt: status, licence, support, and artifacts

### Takeaway
The 1.11 pin left support six days ago. A supported 1.12 set resolves cleanly, but v2 is not yet a safe replacement because PostgreSQL is missing from its adapter lists and ClickHouse is beta.

### Cited Findings
- 1.11: released 2025-12-19, support ended 2026-12-18. 1.12: 2026-07-16 to 2027-07-15. v2.0: 2026-09-14 to 2027-09-13. 1.13 is in beta. Each minor gets one year — [dbt version support](https://docs.getdbt.com/docs/dbt-versions/core)
- Latest patches are 1.12.8 (2026-12-02) and 1.11.17 (2026-11-06) — [PyPI dbt-core](https://pypi.org/pypi/dbt-core/json)
- Fivetran and dbt Labs completed their merger on 2026-06-01 and announced the Fusion runtime as Apache 2.0 dbt Core v2 — [dbt Labs](https://www.getdbt.com/blog/fivetran-dbt-labs-complete-merger-to-create-the-data-infrastructure-for-trusted-ai-agents)
- Names have since changed. `dbt-oss` is the Apache 2.0 subset of v2; `dbt` is the full proprietary binary, formerly Fusion. Core 1.x stays Apache 2.0. A managed service that ships the proprietary binary must keep dbt login accessible (updated 2026-09-15) — [licence FAQ](https://www.getdbt.com/licenses-faq)
- The v2 guide says v1.x "remains fully supported", but new capabilities will land only in v2. v2 downloads adapter drivers from a dbt Labs CDN on first run, and rejects `--models` — [v2 upgrade guide](https://docs.getdbt.com/docs/dbt-versions/dbt-upgrade/upgrading-to-v2.md)
- The v2 adapter list has ClickHouse (beta) but no PostgreSQL — [supported platforms](https://docs.getdbt.com/docs/supported-data-platforms), [available adapters](https://docs.getdbt.com/docs/community-adapters)
- ClickHouse on v2 needs server 25.3+ (26.7+ for `UUID`) and lacks mTLS, connection timeout options, and `loaded_at_field` freshness — [ClickHouse docs](https://clickhouse.com/docs/integrations/connectors/data-ingestion/etl-tools/dbt/dbt-core-v2-fusion-and-platform)
- dbt-clickhouse 1.10.4 (2026-11-24) requires dbt-core `>=1.9,<2.0` — [PyPI](https://pypi.org/pypi/dbt-clickhouse/json)
- dbt v2.0 and v1.11 both write manifest v12 — [manifest docs](https://docs.getdbt.com/reference/artifacts/manifest-json). The newest published schemas are manifest v12 and run-results v6 — [schema index](https://schemas.getdbt.com/)
- Repo: the parser accepts manifest v10 to v12 and run-results v4 to v6 (`calma/crates/calma-dbt/src/artifacts.rs:48-85`).
- Repo: `uv pip compile` for Python 3.12 resolved dbt-core 1.12.8, dbt-postgres 1.11.0, and dbt-clickhouse 1.10.4 with dbt-adapters 1.24.6. Runtime behaviour is untested.

### Inferences
- No parser version change is needed today. Add a v2-generated v12 fixture, because v2 adds optional fields.
- v2's driver download conflicts with air-gapped installs unless drivers are cached. The bare `dbt` package brings the proprietary licence.

### Gaps
- No PostgreSQL date for v2, and no explicit statement that it is unsupported today. A [June 2026 issue](https://github.com/dbt-labs/dbt-adapters/issues/1992) shows the alpha rejecting it.
- Not found: the run-results version written by v2, the manifest version for 1.12, and a final end date for v1.

## ClickHouse and PostgreSQL

### Takeaway
24.8 is unsupported. 26.8 is the better LTS target because 26.3 leaves support in about three months. The main compatibility risk is `ArrowStream` type mapping.

### Cited Findings
- Supported versions are 26.12, 26.11, 26.10, 26.8, and 26.3; all 24.x and 25.x are unsupported — [ClickHouse SECURITY.md](https://github.com/ClickHouse/ClickHouse/blob/master/SECURITY.md)
- End dates: 26.3 LTS on 2027-03-26, 26.8 LTS on 2027-08-27 — [endoflife.date](https://endoflife.date/api/clickhouse.json) (secondary source)
- From the [2026 changelog](https://github.com/ClickHouse/ClickHouse/blob/master/CHANGELOG.md):
  - 26.2: `Date` is written to Arrow as `date32` instead of `uint16`; `output_format_arrow_date_as_uint16` restores the old form.
  - 26.7: a native Arrow reader and writer became the default. 26.8 removed the old implementation, so there is no fallback.
  - 26.9: fixed `ReplacingMergeTree` keeping the wrong row in some inserts.
- 27.1+ stops `CREATE OR REPLACE VIEW` from replacing a table; the dbt-clickhouse fix is unreleased — [dbt-clickhouse changelog](https://github.com/ClickHouse/dbt-clickhouse/blob/main/CHANGELOG.md)
- PostgreSQL 16 is supported to 2028-11-09 and 15 to 2027-11-11; 19 was released on 2026-11-19 — [PostgreSQL versioning](https://www.postgresql.org/support/versioning/)

### Inferences
- Repo: `arrow_util.rs` emits `UInt16` as a number and passes `Date32` through a text formatter. A ClickHouse `Date` should therefore change from a day count to a date string after the upgrade. HYPOTHESIS, not tested: run the same `Date` query on 24.8 and 26.8.
- Upgrade tests: `Date`, `Decimal`, `UUID`, and nullable round trips; `FINAL` with `is_deleted`; `EXCHANGE TABLES`.

### Gaps
- A keyword search of the backward-incompatible entries for 24.9 to 26.12 found no change to `readonly=2` or removal of `EXCHANGE TABLES`. That is not proof; container tests were not run.
- The exact 24.8 end date was not verified.

## chrono, time zones, and cron crates

### Takeaway
Both advisories are real, but they report lack of maintenance, not a vulnerability. For a scheduler, the concrete problem is that chrono-tz will not receive time-zone rule updates.

### Cited Findings
- RUSTSEC-2026-0543 (chrono) and RUSTSEC-2026-0555 (chrono-tz) are dated 2026-09-14, informational, with no patched version. Both recommend jiff; the first also lists time — [0543](https://github.com/rustsec/advisory-db/blob/main/crates/chrono/RUSTSEC-2026-0543.md), [0555](https://github.com/rustsec/advisory-db/blob/main/crates/chrono-tz/RUSTSEC-2026-0555.md)
- The maintainer confirmed on 2026-08-02 that chrono-tz will no longer follow time-zone database changes — [chrono #1768](https://github.com/chronotope/chrono/issues/1768).
- jiff reached 1.0.0 on 2026-11-15 and 1.1.1 on 2026-12-09 — [crates.io](https://crates.io/crates/jiff)
- arrow-rs is migrating, but chrono is in its public API and removal is a separate, undated decision — [arrow-rs #9183](https://github.com/apache/arrow-rs/issues/9183). An optional jiff feature merged on 2026-11-25 — [#11482](https://github.com/apache/arrow-rs/pull/11482)
- DataFusion is waiting for arrow — [#23568](https://github.com/apache/datafusion/issues/23568). sqlx has an open jiff pull request — [#4552](https://github.com/transact-rs/sqlx/pull/4552)

| Crate | Latest release | Time library | Assessment |
|---|---|---|---|
| [croner](https://crates.io/crates/croner) | 5.1.2, 2026-12-23 | chrono (default) or jiff | Active, but two major versions since August 2026 |
| [cron-parser](https://crates.io/crates/cron-parser) | 0.13.0, 2026-11-25 | jiff | Active alternative |
| [cron](https://crates.io/crates/cron) | 0.17.0, 2026-06-18 | chrono only | Avoid for new code |
| [tokio-cron-scheduler](https://crates.io/crates/tokio-cron-scheduler) | 0.15.1, 2025-10-28 | Not checked | No release in 14 months |
| [saffron](https://crates.io/crates/saffron) | 0.1.0, 2021-02-01 | Not checked | Stale |

### Inferences
- RECOMMENDATION: use jiff 1.x and croner 5 with `default-features = false, features = ["std", "jiff"]`. Store UTC instants plus the IANA zone name, and test daylight-saving gaps and overlaps.
- Leave existing chrono code (17 files) until arrow and sqlx move, with a dated exception for both advisories.
- Repo: `cargo audit` lists both as "allowed warnings"; chrono-tz arrives through arrow-array.

### Gaps
- croner's daylight-saving behaviour is untested.

## Rust data stack cadence and project governance

### Takeaway
Upgrades are frequent and must move together. uv's owner may change, and sqlx has moved.

### Cited Findings
- Arrow allows one breaking major per quarter: 61.0.0 is planned for January 2027 and 62.0.0 for April 2027 — [arrow-rs README](https://github.com/apache/arrow-rs#release-versioning-and-schedule)
- DataFusion shipped 53 (2026-03-23), 54 (06-08), 55 (08-18), and 56 (11-24) — [crates.io](https://crates.io/crates/datafusion). Version 56 requires arrow `^60.1` and sqlparser `^0.63` — [dependencies](https://crates.io/crates/datafusion/56.0.0/dependencies)
- sqlparser shipped 0.61 to 0.64 during 2026 — [crates.io](https://crates.io/crates/sqlparser)
- OpenAI announced its acquisition of Astral, maker of uv, on 2026-03-19 and pledged continued open-source support — [OpenAI](https://openai.com/index/openai-to-acquire-astral). uv remains MIT or Apache 2.0, with 0.14.0 released 2026-12-17 — [PyPI](https://pypi.org/pypi/uv/json)
- sqlx now lives at [transact-rs/sqlx](https://github.com/transact-rs/sqlx); the old address redirects. 0.9.1 was released in November 2026.

### Inferences
- Expect about four coordinated upgrades in 2027. sqlparser needs the most care because the SQL guard depends on its syntax tree; rerun all guard rejection tests each time.
- Pin the uv version and checksum.

### Gaps
- Whether the Astral deal closed, and why sqlx moved, were not established. Upgrade effort was not measured.

## Compliance

### Takeaway
The Cyber Resilience Act does not appear to apply to free, unmonetised software published by an individual. Selling the product changes that. This is not legal advice.

### Cited Findings
- In force since 2024-12-10; reporting since 2026-09-11; main obligations from 2027-12-11 — [European Commission](https://digital-strategy.ec.europa.eu/en/policies/cyber-resilience-act)
- Free and open-source software that its manufacturer does not monetise is not a commercial activity. Manufacturers must report exploited vulnerabilities within 24 and 72 hours and give at least five years of support, or the expected use time if shorter. Stewards need a documented security policy — [Regulation 2024/2847](https://eur-lex.europa.eu/eli/reg/2024/2847/oj/eng), recital 18 and Articles 13, 14, 24
- Commission guidance of 2026-07-27 (non-binding), as summarised by a law firm: an individual offering a free version is out of scope; a legal person with free and paid versions has steward duties for the free one; separately sold support is not market placement; donations count if they work as a price — [Orrick](https://www.orrick.com/en/Insights/2026/09/EU-Cyber-Resilience-Act-New-Guidance-Clarifies-Scope-Reporting)

### Inferences
- A paid edition is the clearest trigger. Recital 15 treats a support price as a possible sign of commercial activity, so get legal advice before selling support.
- A security policy, private reporting channel, SBOM, and stated support period are useful in either case.

### Gaps
- The guidance text did not load, so its content rests on law-firm summaries.
- GDPR, NIS2, and non-EU rules on stored credentials were not researched.

## Supply-chain incidents and CI practice

### Takeaway
2026 attacks hit GitHub Actions, PyPI, npm, and crates.io. Mutable action tags are this repository's clearest exposure.

### Cited Findings
- 2026-03-19: attackers force-pushed 76 of 77 `trivy-action` tags; the advisory recommends full commit SHAs — [GHSA-69fq-xp46-6x23](https://github.com/aquasecurity/trivy/security/advisories/GHSA-69fq-xp46-6x23)
- 2026-08-20: malicious `arrayref` 0.3.10, `internment` 0.8.7, and `append-only-vec` 0.1.9 were live for 86 to 107 minutes — [Rust blog](https://blog.rust-lang.org/2026/08/20/supply-chain-attack-on-arrayref/). Repo: none is in `Cargo.lock`.
- 2026-10-28: Actions lockfiles became generally available, including on Free plans — [GitHub](https://blog.github.com/changelog/2026-10-28-github-actions-workflow-lockfiles-are-generally-available/). GitHub says a lockfile supersedes SHA pinning where adopted — [secure use](https://docs.github.com/en/actions/reference/security/secure-use)
- 2026-09-23: runners dropped Node 20 and run JavaScript actions on Node 24 — [GitHub](https://blog.github.com/changelog/2026-09-24-node-20-is-no-longer-available-in-github-actions/)
- npm 12 blocks install scripts by default; tokens that bypass 2FA lose direct publishing around January 2027 — [GitHub](https://blog.github.com/changelog/2026-07-08-npm-install-time-security-and-gat-bypass2fa-deprecation/)
- Repo: `ci.yml` uses `@v4`, `@v2`, and `@stable` references and has no `permissions` block.

### Inferences
- Order of work: (1) add an Actions lockfile and read-only `permissions`; (2) update actions to Node 24 releases; (3) use `--locked` for Cargo and hash-locked dbt packages; (4) pin container images by digest; (5) publish releases with checksums, an SBOM, and signed provenance.
- Delay routine dependency updates by a few days.

### Gaps
- Current CI status was not checked.
