# Calma Spec 01 — Review Report (v1 → v2)

- **Reviewer:** Claude (Opus 5.5) & Antigravity, requested by rasridho06
- **Date:** 2026-12-19 (Updated & Approved: 2026-12-20)
- **Reviewed documents:**
  - `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice.md` (v1, now marked *Superseded*)
  - `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md` (revised in place to Revision 3, *Approved*)
- **Result:**
  - `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (*Approved*)
  - An Indonesian translation (`…-v2.id.md`) was produced at the time; it was removed on 2026-12-23 when the documentation became English-only (still in git history).
- **Context source:** Antigravity/Paseo session `cec2de1a-87e8-4419-9e9c-b197b09cac9d` (grill-me Q1–Q17, naming, spec writing)

---

## 1. Summary

Structurally, Spec 01 v1 was complete: `spec_validator.py --strict` scored it **100/100** (run 2026-12-19). That validator only checks that the sections exist (Context, FR, NFR, AC, and so on), not that they are technically correct.

The content review found **21 findings in Spec 01** (1 Critical, 5 High, 12 Medium, 3 Low), **7 findings in the roadmap**, and one proposal. The heaviest problems were in four areas:

1. **Query plane security.** A read-only AST check alone is not enough. A `SELECT` calling `url()` or `pg_read_file()` still passes.
2. **Sync correctness.** Late-committed rows could be lost permanently. A run could be locked forever after a worker crash.
3. **Publish isolation.** Publishing one dashboard also changed other dashboards using the same metric.
4. **VCS data model.** The branch HEAD was not modelled, although EC-3 depends on it.

All findings were addressed in **v2**, which adds **end-to-end SDLC governance (§7)** and the locked owner decisions (§8, 2026-12-20). Spec 01 v2 still passes the validator at **100/100** and is **Approved**.

Severity definitions:

| Severity | Meaning |
|---|---|
| Critical | Can cause data leakage or unauthorized access |
| High | Can cause wrong or lost data, or a stuck system with no way out |
| Medium | Design debt that is expensive to fix once code is written |
| Low | Gap in contract completeness or documentation |

---

## 2. Scope, Method & Evidence

| Step | Result | Evidence (2026-12-19) |
|---|---|---|
| Read the transcript of session `cec2de1a` | 8 user messages; grill-me decisions Q1–Q17 and the name **Calma**. The session ended with the agent offering options A/B/C for Specs 02–06; the user had not chosen | Paseo `get_agent_activity` + Antigravity DB `89fa70c1-…db` |
| Validator v1 | 100/100, 0 errors | `spec_validator.py --file <v1> --strict` |
| Validator v2 | 100/100, 0 errors | `spec_validator.py --file <v2> --strict` |
| Verified claims about the old repo | `'****'` at `src/lib/crypto.ts:3,7`; `'admin123'` at `src/lib/auth.ts:5`; `nextRunAt: new Date(Date.now() + 3600_000)` at `src/lib/scheduler/runner.ts:107` | `grep` on `lentera-bi-platform-source/` |
| Verified the crate name | `calma` is not taken (HTTP 404, `crate 'calma' does not exist`) | `curl https://crates.io/api/v1/crates/calma` |
| Restored v1 | v1 had been edited in place during an earlier review, then restored from `write_file` step 134 of the Antigravity transcript (613 lines, matching line for line the file read at the start of the review) | Antigravity DB step 134 |

**Not re-measured:** the figure "29 vulnerabilities (4 Critical, 13 High, 12 Moderate)" comes from `npm audit` in an earlier session. It was not re-run in this review.

---

## 3. Strengths of v1 (kept in v2)

- **Explicit architecture decisions.** Q1–Q17 are recorded with the rejected options and reasons (roadmap §3, §6).
- **The Zero Simulation policy** targets real stubs in the old repo: `'****'`, `admin123`, and the `+1h` scheduler (verified, see §2).
- **`dbt-core` is not cloned.** Macro and adapter compatibility remain 100% those of real dbt.
- **Disciplined spec boundaries.** Out of Scope OS-1 to OS-9 stops Spec 01 from spreading into dbt, DAG, ML, CDC, or branching.
- **Testable contracts.** Typed TypeScript API contracts, a per-table data model, and Given/When/Then ACs with concrete numbers (25,000 / 25,500 rows).
- **Security foundations point the right way.** `argon2id`, AES-256-GCM with random nonces, fail-closed startup in production, and connectors excluded from VCS.
- **Undo/Redo and commit are separate** layers, so not every drag becomes a commit.

---

## 4. Spec 01 Findings

| ID | Sev. | Area | Finding in v1 | Failure scenario | Fix in v2 | v2 location |
|---|---|---|---|---|---|---|
| F-01 | **Critical** | Security / Query | Read-only enforced only via AST (`sqlparser`) | An editor sends `SELECT * FROM url('http://169.254.169.254/…')` (ClickHouse) or `SELECT pg_read_file('/etc/passwd')` (PG). It passes as a `SELECT` → SSRF or reading files on the DB server | Per-dialect function denylist, database-level read-only (`BEGIN READ ONLY`, `readonly=2`), fail-closed parsing, fail-closed table resolution | FR-10a, AC-13 |
| F-02 | High | Security | An editor could create a connector to any host | The connector test endpoint used to scan internal network ports | `CALMA_CONNECTOR_HOST_ALLOWLIST` mandatory (fail-closed) with `CALMA_ENV=production`, checked after DNS resolution | FR-6, AC-2, EC-13 |
| F-03 | High | Sync | Incremental window `>= last_cursor_value` with no lookback | A long PG transaction commits a row with `updated_at < cursor` after the run ends → the row is never synced | `cursorLookback` (default 5 minutes for timestamps), `cursorSafetyLag`, a `rows_skipped_null_cursor` counter | FR-12, AC-14 |
| F-04 | High | Sync / Ops | No worker lease or heartbeat | A worker is `SIGKILL`ed while `running` → the run never finishes → every trigger returns `409` forever | FR-19: heartbeat, `WORKER_LOST` recovery, atomic `UPDATE` run claim, partial unique index | FR-19, AC-14, `sync_runs` |
| F-05 | High | BI | `published_commit_id` stored per asset | Dashboards A and B use the GMV metric. Publishing A also changes the GMV seen by viewers of B | Publishing pinned per dashboard; viewers resolve all dependencies from the pinned commit tree | FR-15, AC-15 |
| F-06 | High | VCS data model | No branch HEAD table, although EC-3 returns `headCommitId` | The implementer must guess the source of truth for HEAD → commit race | `workspace_branches` table + `BEGIN IMMEDIATE` | Data Models, EC-3 |
| F-07 | Medium | Sync | `_calma_version` = "epoch-ms/sequence" (ambiguous) | Clock goes backwards, or two runs in the same ms → the old version wins deduplication | Monotonic per-pipeline `run_seq` from SQLite | FR-11, `sync_runs.run_seq` |
| F-08 | Medium | Sync | Source hard deletes not addressed; the target engine had no delete marker | Target data silently diverges. Spec 05 CDC would have to recreate tables because the engine cannot be `ALTER`ed | Limitation documented, `deletesPropagated: false`, two-argument `ReplacingMergeTree(_calma_version, _calma_is_deleted)` from day one (ClickHouse 24.8 LTS) | FR-11, AC-8, EC-11 |
| F-09 | Medium | Sync | `EXCHANGE TABLES` assumed always available; shared staging name `_calma_staging`; inconsistent snapshot | Failure on non-`Atomic` databases; staging collisions between pipelines; a full snapshot reads mixed data | `Atomic` precondition check; per-run staging; `REPEATABLE READ` transaction | FR-12, EC-14 |
| F-10 | Medium | Sync | Unsupported types and `NUMERIC` without precision undefined | Array/enum or unbounded `NUMERIC` columns fail at run time, or are silently truncated | Rejected at pipeline creation (`excludeColumns` to opt out); `NUMERIC` without precision → `String`, visible in the preview | FR-11, FR-13 |
| F-11 | Medium | VCS storage | Full workspace `snapshot_json` stored per commit | Size grows with *asset count × commit count* (analysis, not measured) → risk of violating NFR-2 | Content-addressed `asset_blobs` + `commit_tree_entries` | FR-17, Data Models |
| F-12 | Medium | VCS UX | Any stale parent immediately returned `409 HEAD_MOVED` | Two editors change different charts → one is always rejected | Per-asset optimistic check via `baseBlobHash`; non-conflicting edits fast-forward | FR-17, EC-3, AC-15 |
| F-13 | Medium | VCS | JSON pointers based on array indexes | Reordering widgets moves the blame of every field to the latest commit | Canonical JSON (RFC 8785 key order) + arrays keyed by ID (`/layout/<chartId>/w`) | FR-17, AC-12 |
| F-14 | Medium | Security | Composed SQL (Dataset `sql`, Metric `expression`/`filterSql`) not guarded | `expression: "SUM(x)) ; DROP …"` executes when a viewer opens the dashboard | The same guard runs at commit time and before every chart-data execution | FR-10a(5), AC-13 |
| F-15 | Medium | Auth | No login rate limit, session TTL, or user disabling; CSRF active only when configured | Password brute force; a departed user's session cannot be revoked; the default deployment is CSRF-prone | Rate limit 5 per 15 minutes → `429`; 12-hour TTL; `PATCH /users/:id` with `disabled`; Origin check on by default | FR-4, EC-9, EC-12 |
| F-16 | Medium | Secrets | Key behaviour in dev mode undefined; no `key_id`; no AAD | Developers tempted to store plaintext in dev; key rotation cannot find old rows; ciphertext can be moved between rows | `master.key` generated automatically (0600), `key_id` per ciphertext, connector ID used as AAD | FR-3, `connectors.key_id` |
| F-17 | Medium | Scope | 18 FRs (security, connectors, sync, BI, VCS) with no intermediate gate | A very long time before anything can be verified; scope creep | Milestones M1–M4 with ACs as exit criteria | "Delivery Milestones" |
| F-18 | Medium | Testability & SDLC | Zero Simulation had no CI enforcement; no version matrix or operational gate | Tests silently use mocks; unclear ClickHouse/PG version support; SQLite WAL backups prone to corruption | NFR-9 (`testcontainers-rs`, `versions.toml`: PG 16 + ClickHouse 24.8 LTS, `docker-compose.dev.yml` for DBeaver), NFR-10 (how to measure NFR-2/NFR-3), NFR-11 (CI/CD SDLC, `calma backup`, graceful shutdown) | NFR-9, NFR-10, NFR-11, AC-1 |
| F-19 | Low | API | No list/patch user, get/patch/delete pipeline, or unpublish endpoints; ambiguous asset write path | The implementer adds asset CRUD routes that bypass VCS | All asset writes go through `POST /commits`; missing endpoints added | FR-14, API Contracts |
| F-20 | Low | Integrity | A referenced connector could be deleted; viewers could see unpublished dashboards; "workspace" undefined | Orphaned datasets and pipelines; viewers see draft titles | `409` for connectors in use; the viewer list holds only published dashboards; 1 workspace per instance | FR-6, AC-4, Context |
| F-21 | Low | Scope | Caching, run cancellation, and server-side drafts not mentioned | Unclear expectations during implementation | Stated explicitly as OS-10 to OS-13 | Out of Scope |

---

## 5. Roadmap Findings (fixed in place, Revision 2)

| ID | Sev. | Finding | Fix |
|---|---|---|---|
| R-01 | High | The "single binary, zero runtime" claim contradicts dbt and ML needing Python | The exception is stated honestly: Calma-managed `uv`, an override for air-gapped hosts, core features work without Python (§2 Goals) |
| R-02 | High | CDC replication slot risk not mentioned. An unconsumed slot retains WAL until the **source** PG disk is full | WAL retention guard in the Spec 05 row + risk table §7 |
| R-03 | Medium | "Arrow IPC zero-copy" across the Rust→Python process boundary is inaccurate | Changed to "Arrow IPC (memory-mapped)"; notes that data is still written once (§3, Spec 04 row) |
| R-04 | Medium | A notebook with a home-grown kernel is a separate product | Recommended `ipykernel` + the Jupyter protocol; Calma only builds the cell UI and Arrow handoff |
| R-05 | Medium | Q11 and the `calma-auth` crate mention JWT, while Spec 01 uses opaque server-side sessions | Unified on revocable opaque sessions, no JWT |
| R-06 | Low | `.pkl`/`.joblib` artifacts in the Model Registry execute code on load | Only artifacts produced by Calma runs may be loaded (Spec 04 row) |
| R-07 | Low | npm audit figures from an old session presented as current fact | Labelled "must be re-measured before quoting" (§1) |

Note: there is no separate copy of roadmap Revision 1. Changes are limited to the rows above plus the new §7 (Top Risks) and §8 (Open Proposal).

---

## 6. Not Yet Verified (HYPOTHESIS / to check)

| Item | Status | How to verify |
|---|---|---|
| Minimum ClickHouse version supporting `ReplacingMergeTree(ver, is_deleted)` | Documentation verified (2026-12-20): supported since ClickHouse 23.2/23.3, compatible with the `clickhouse/clickhouse-server:24.8` LTS pin; container DDL test to follow in M3 | Run the AC-8 integration test (`CREATE TABLE ... ReplacingMergeTree(_calma_version, _calma_is_deleted)`) against the `24.8` image in `versions.toml` (M3) |
| Whether `readonly=2` in ClickHouse also blocks the `url()`/`file()` table functions | Not verified. v2 therefore does not rely on it: the AST denylist remains mandatory | AC-13 run against a real ClickHouse |
| Tree cost of ~75 KB per commit at 500 assets | HYPOTHESIS (untested), computed from an assumed ~150 bytes per row | `calma bench seed --assets 500 --commits 2000` (NFR-10) |
| Completeness of the PG/ClickHouse function denylist in FR-10a | Not provably complete; still an initial list | Audit the `pg_proc` and `system.table_functions` catalogs at the pinned versions |
| Default `cursorLookback` of 5 minutes | A design default, not measured on a real workload | Measure the longest transaction on the source PG (`pg_stat_activity.xact_start`) |
| The 29 npm vulnerabilities figure | From an earlier session, not re-measured | `npm audit --json` in `lentera-bi-platform-source/` |

---

## 7. End-to-End SDLC (Software Development Life Cycle)

The whole software development life cycle is applied to Spec 01 v2, from requirements discovery to daily operations:

| SDLC phase | Artifact / mechanism in Calma Spec 01 | Exit gate |
|---|---|---|
| **1. Requirements & Discovery** | Security/feature audit of `lentera-bi-platform-source/` + *grill-me* session Q1–Q17 (`roadmap.md` §1, §6) | Old-system gaps verified (`file:line`), scope boundaries OS-1–OS-13 locked |
| **2. Architecture & Specification** | Spec 01 v2 (`FR-1`–`FR-19`, `NFR-1`–`NFR-11`, TypeScript contracts, table schemas) | `spec_validator.py --strict` score **≥ 80** (achieved **100/100**) |
| **3. Peer & Security Review** | This review report (`F-01`–`F-21`, `R-01`–`R-07`), fail-closed `CALMA_MASTER_KEY` & `CALMA_CONNECTOR_HOST_ALLOWLIST` in production, layered SQL guard (`FR-10a`) | All Critical/High findings closed and owner decisions locked (§8) |
| **4. Test Design & Local Dev Env** | Test stub extraction via `test_extractor.py` (`AC-1`–`AC-15`, `EC-1`–`EC-14`), `calma/ci/versions.toml` pins (`postgres:16-alpine`, `clickhouse/clickhouse-server:24.8`), and a dev-only `calma/docker-compose.dev.yml` | All test stubs fail initially (TDD *Red*); `calma.db` (SQLite), PG 16, and ClickHouse 24.8 can be opened directly in **DBeaver** |
| **5. Incremental TDD Implementation** | Staged execution **M1 → M2 → M3 → M4** with no DB mocks in AC tests (*Zero Simulation*) | All ACs & ECs of the active milestone *Green* before the next one starts |
| **6. CI/CD & Security Audit** | `.github/workflows/ci.yml` (`NFR-11`): spec validator, `web/` typecheck + build, `cargo fmt --check`, `cargo clippy -- -D warnings`, testcontainers AC/EC, `NFR-10` benchmark, and `cargo audit` (`NFR-7`) | CI pipeline 100% green, 0 Critical/High advisories in `cargo audit` |
| **7. Deployment, Logging & Operations** | Single `calma serve` binary (`NFR-5`), audit/sync/VCS logs in SQLite WAL (`audit_events`, `sync_runs`, `workspace_commits`) + JSON HTTP runtime logs (`tracing`, `NFR-6`), consistent online backup `calma backup --output` (`VACUUM INTO`), and graceful `SIGTERM`/`SIGINT` shutdown (`NFR-11`, `AC-1`) | Backup passes `PRAGMA integrity_check = "ok"` while the server is live; shutdown exits `0` within 10 seconds |

---

## 8. Owner Decisions (Locked 2026-12-20)

1. **When to write Specs 02–06:** **Option A** — after Spec 01 is finished, so that Spec 01 implementation stays focused and its real findings feed Specs 02–06.
2. **Proposal P1 (roadmap §8):** **Approved** — Spec 03 (DAG Orchestrator) only depends on Spec 01 (`sync` + `dashboard refresh` tasks first; `dbt` and `notebook` tasks follow when Spec 02 and Spec 04 are done), so Spec 02 and Spec 03 can proceed in parallel.
3. **Version matrix (`calma/ci/versions.toml`):** **PostgreSQL 16** (`postgres:16-alpine`) and **ClickHouse 24.8 LTS** (`clickhouse/clickhouse-server:24.8`). With ClickHouse 24.8 LTS (≥ 23.2), `FR-11` uses `ReplacingMergeTree(_calma_version, _calma_is_deleted)` from day one.
4. **`CALMA_CONNECTOR_HOST_ALLOWLIST` security default:** **Mandatory (fail-closed) in production** (`CALMA_ENV=production`); optional with a startup log warning in dev/test so local Docker connections stay practical.
5. **Metadata/log database & local DBeaver inspection:** **Option A** — application metadata and logs (`audit_events`, `sync_runs`, `workspace_commits`) stay in **SQLite WAL** (`calma.db`), with `calma/docker-compose.dev.yml` for a local PostgreSQL 16 & ClickHouse 24.8 so all three can be opened directly in **DBeaver** without violating `NFR-5`.

---

## 9. Suggested Next Steps

1. [x] Owner reads v2, approves the end-to-end SDLC addition, and locks all §8 decisions (2026-12-20).
2. [x] Spec 01 v2 and the Roadmap set to *Approved* (2026-12-20).
3. [ ] Run `test_extractor.py --file docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` to generate test stubs for AC-1 to AC-15.
4. [ ] Write an implementation plan for **M1 only** (runtime, SQLite WAL + backup, master key + fail-closed config, auth/RBAC/bootstrap, SPA shell, basic CI), then work test-first until AC-1 to AC-4 (auth part) pass against the real system.
