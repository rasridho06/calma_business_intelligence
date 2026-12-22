# Calma Spec 01 — Milestone M1 (Runtime & Security Core) Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Ship the single-binary `calma` Milestone M1 vertical core: SQLite WAL store with online backup, fail-closed production config, AES-256-GCM secret encryption, `argon2id` multi-user auth/RBAC/bootstrap/rate-limit/CSRF, structured JSON tracing, embedded Vite/React 19 SPA shell, and SDLC CI pipeline passing `AC-1`, `AC-2`, `AC-3`, `AC-4 (auth)`, `EC-2`, `EC-8`, `EC-9`, and `EC-12`.

**Architecture:** A 5-crate Rust workspace under `calma/crates/` (`calma-core`, `calma-store`, `calma-auth`, `calma-api`, `calma-cli`) plus a build-time-only Vite/React 19 SPA (`calma/web/`) embedded into `calma-cli` via `rust-embed`. Storage access goes through async repository traits backed by `sqlx` SQLite WAL so a future PostgreSQL metadata store can swap in without changing API/auth logic.

**Tech Stack:** Rust stable (2021 edition), `axum`, `tokio`, `sqlx` (`sqlite`, runtime-tokio, migrate), `aes-gcm`, `argon2`, `sha2`, `rand`, `ipnet`, `clap`, `tracing` + `tracing-subscriber` (JSON), `rust-embed`, Vite + React 19 + TypeScript + Tailwind 4.

**Spec:**
- Approved Spec (EN): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`
- Approved Spec (ID): `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.id.md`
- Extracted TDD Stubs: `docs/superpowers/plans/2026-12-20-calma-spec-01-test-stubs.rs`

## Environment Prerequisites (Verified 2026-12-20)

- Installed on host: `node v24.3.0`, `npm 11.4.2`, `gcc`/`cc`.
- **Missing on host (must install before Task 1 execution):**
  - Rust toolchain (`rustup`, `rustc`, `cargo`, `rustfmt`, `clippy`): `curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y`
  - Security audit tool (`NFR-7`): `cargo install cargo-audit`
  - Docker Engine/Compose: **not required for M1** (M1 tests against real local SQLite WAL); required before M2 (`calma/docker-compose.dev.yml` + `testcontainers-rs`).

## Global Constraints

- License: `Apache-2.0` declared in `calma/Cargo.toml` and `calma/LICENSE` (`NFR-7`).
- Zero Simulation: no hardcoded default credentials (`admin@lentera.io` / `admin123`), no plaintext or `'****'` secret fallback, no mocked SQLite in AC tests (`FR-3`, `FR-5`, `NFR-9`).
- Fail-closed production startup (`CALMA_ENV=production`): `CALMA_MASTER_KEY` MUST be 32 bytes (base64 or 64-char hex) and `CALMA_CONNECTOR_HOST_ALLOWLIST` MUST be set and non-empty; missing/invalid values exit non-zero before binding HTTP port (`FR-3`, `FR-6`, `AC-2`).
- Dev master key fallback (`CALMA_ENV != production`): auto-generate 32 random bytes once to `CALMA_DATA_DIR/master.key` with file mode `0600` and log a warning (`FR-3`).
- Secret encryption: `AES-256-GCM`, unique random 96-bit (12-byte) nonce per record, connector ID bound as AEAD associated data (AAD), `key_id` = first 8 bytes of `SHA-256(master_key)` as 16-char lowercase hex (`FR-3`). Decrypted secrets MUST redact to `"[REDACTED]"` in logs/errors/responses (`NFR-1`).
- Password hashing: `argon2id` with memory `>= 19456` KiB (19 MiB), iterations `>= 2`, parallelism `>= 1` (`FR-4`, `NFR-1`).
- Sessions: opaque 32-byte random token, stored as `SHA-256` hex in `sessions.id`, delivered in `HttpOnly`, `SameSite=Lax` cookie (`+ Secure` when `CALMA_ENV=production`), absolute TTL default `12 h` configurable (`FR-4`).
- Login rate limit: 5 failed attempts per 15 minutes per email and per client IP → HTTP `429` (`RATE_LIMITED`) with `Retry-After` header (`FR-4`, `EC-12`).
- CSRF protection: mutating cookie-authenticated endpoints verify `Origin` (or `Referer` if `Origin` absent) matches server origin or `CALMA_ALLOWED_ORIGINS`; enabled by default; reject missing headers (`EC-9`).
- SQLite pragmas: `journal_mode=WAL`, `foreign_keys=ON`, `busy_timeout=5000` (`FR-2`, `EC-8`).
- Observability: `GET /api/v1/health` returns `{ status: "ok", db: "ok" | "error", version: "<semver>" }`; `tracing` emits structured JSON logs containing `request_id`, `user_id`, HTTP method/path, status, duration ms (`NFR-6`).
- Operations & CI: `calma backup --output <path>` executes online SQLite `VACUUM INTO`; `SIGTERM`/`SIGINT` drains within 10 s and exits `0`; `.github/workflows/ci.yml` runs spec validator, `web/` typecheck+build, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test`, and `cargo audit` (`NFR-11`, `AC-1`).
- UI: English copy, clean rendering at viewport `>= 1280x720`, zero Node.js runtime dependency in release binary (`NFR-5`, `NFR-8`).
- Pinned containers (`calma/ci/versions.toml` & dev-only `calma/docker-compose.dev.yml`): `postgres:16-alpine` and `clickhouse/clickhouse-server:24.8` (`NFR-9`).

## Review Focus

1. **Malformed or empty-token `CALMA_CONNECTOR_HOST_ALLOWLIST` in production** (e.g., `", ,"` or `"10.0.0.1/99"`) → MUST fail closed at startup with a clear error rather than silently allowing all hosts. *(Pinned in Task 2)*
2. **Email case/whitespace variants on bootstrap, login, and rate limiting** (e.g., `"Ops@Example.COM "` vs `"ops@example.com"`) → MUST normalize (`trim().to_ascii_lowercase()`) so duplicate users or rate-limit bypasses cannot occur. *(Pinned in Task 4 & Task 5)*
3. **Cross-row ciphertext swap (wrong AAD) or rotated/wrong `CALMA_MASTER_KEY`** → MUST fail decryption with `SECRET_DECRYPTION_FAILED` (HTTP `500`), never panic, and never emit plaintext, key bytes, or ciphertext in logs/errors. *(Pinned in Task 2)*
4. **Disabled user or logged-out session cookie replay** → disabling a user (`PATCH /api/v1/users/:id { disabled: true }`) MUST immediately revoke all existing sessions and block subsequent logins with `401 UNAUTHORIZED`. *(Pinned in Task 5)*
5. **Unknown `/api/v1/*` routes vs SPA client-side fallback & `calma backup` target safety** → unknown `/api/v1/*` MUST return JSON `404 NOT_FOUND` (never `index.html`), while non-API paths serve embedded `index.html`; `calma backup --output <path>` MUST produce a valid snapshot passing `PRAGMA integrity_check = "ok"` even while `calma serve` writes to WAL, and refuse overwriting an existing file unless removed cleanly. *(Pinned in Task 3 & Task 7)*

---

## File Map

```text
.github/workflows/ci.yml                               # Task 1: SDLC CI gate
calma/Cargo.toml                                       # Task 1: workspace root (Apache-2.0)
calma/LICENSE                                          # Task 1: Apache-2.0 text
calma/ci/versions.toml                                 # Task 1: PG 16 + ClickHouse 24.8 LTS pin
calma/docker-compose.dev.yml                           # Task 1: Dev-only PG 16 + CH 24.8 for DBeaver
calma/crates/calma-core/src/
  lib.rs, config.rs, crypto.rs, error.rs, redaction.rs # Task 2
calma/crates/calma-store/
  migrations/0001_m1_core.sql                          # Task 3
  src/lib.rs, models.rs, traits.rs, sqlite.rs          # Task 3
calma/crates/calma-auth/src/
  lib.rs, password.rs, session.rs, rate_limit.rs,
  csrf.rs, rbac.rs                                     # Task 4
calma/crates/calma-api/src/
  lib.rs, state.rs, middleware.rs,
  routes/{mod.rs, health.rs, auth.rs, users.rs,
          connectors.rs, dashboards.rs, rbac_stubs.rs} # Task 5
calma/crates/calma-api/tests/m1_api_tests.rs           # Task 5: AC-2, AC-3, AC-4(auth), EC-9, EC-12
calma/web/                                             # Task 6: Vite + React 19 + TS + Tailwind 4 shell
calma/crates/calma-cli/src/
  main.rs, cli.rs, embed.rs, server.rs                 # Task 7
calma/crates/calma-cli/tests/m1_cli_e2e.rs             # Task 7: AC-1, AC-2(startup), AC-3(CLI), NFR-11
```

---

### Task 1: Workspace Scaffold, Pinned Versions, Dev Compose & CI Pipeline

**Files:**
- Create: `calma/Cargo.toml`
- Create: `calma/LICENSE`
- Create: `calma/ci/versions.toml`
- Create: `calma/docker-compose.dev.yml`
- Create: `.github/workflows/ci.yml`
- Create: `calma/crates/{calma-core,calma-store,calma-auth,calma-api,calma-cli}/Cargo.toml` and minimal `src/lib.rs` / `src/main.rs`

**Interfaces:**
- Consumes: none
- Produces: Compilable 5-crate Rust workspace (`calma/Cargo.toml`) with shared workspace dependency versions and Apache-2.0 metadata; pinned image manifest `calma/ci/versions.toml` (`postgres = "postgres:16-alpine"`, `clickhouse = "clickhouse/clickhouse-server:24.8"`).

- [ ] **Step 1: Verify Rust toolchain is available**

Run: `rustc --version && cargo --version`
Expected: Rust 1.80+ and Cargo printed (if missing, install via `rustup` per Environment Prerequisites).

- [ ] **Step 2: Create workspace root, license, pinned versions, and dev compose**

Create:
- `calma/Cargo.toml` with `[workspace]` (`resolver = "2"`, members `crates/calma-core`, `crates/calma-store`, `crates/calma-auth`, `crates/calma-api`, `crates/calma-cli`), `[workspace.package]` (`version = "0.1.0"`, `edition = "2021"`, `license = "Apache-2.0"`), and `[workspace.dependencies]` pinning `axum`, `tokio`, `sqlx` (`runtime-tokio`, `sqlite`, `migrate`), `serde`, `serde_json`, `thiserror`, `anyhow`, `uuid`, `chrono`, `aes-gcm`, `argon2`, `sha2`, `hex`, `base64`, `rand`, `ipnet`, `clap`, `tracing`, `tracing-subscriber`, `rust-embed`, `mime_guess`, `tower`, `tower-http`, `http`.
- `calma/LICENSE` with standard Apache-2.0 license text.
- `calma/ci/versions.toml`:
  ```toml
  [images]
  postgres = "postgres:16-alpine"
  clickhouse = "clickhouse/clickhouse-server:24.8"
  ```
- `calma/docker-compose.dev.yml` defining dev-only `postgres` (`postgres:16-alpine`, port `5432:5432`, user/pass/db `calma`/`calma_dev`/`calma_source`) and `clickhouse` (`clickhouse/clickhouse-server:24.8`, ports `8123:8123`, `9000:9000`, user/pass `calma`/`calma_dev`, DB `calma_analytics`) with header comment documenting direct DBeaver connectivity alongside `CALMA_DATA_DIR/calma.db`.

- [ ] **Step 3: Create the 5 minimal crate manifests and stub entrypoints**

Create `Cargo.toml` (inheriting `version.workspace = true`, `edition.workspace = true`, `license.workspace = true`) and empty `src/lib.rs` (or `fn main() {}` in `calma-cli/src/main.rs`) for all 5 crates.

- [ ] **Step 4: Create `.github/workflows/ci.yml` (`NFR-11`)**

Define jobs that run on PR and push to main/feature branches:
1. `spec-validate`: runs `python3` check verifying spec markdown validity when `spec_validator.py` is available or skips gracefully if external skill script absent; checks `calma/ci/versions.toml` exists.
2. `web-build`: `cd calma/web && npm ci && npx tsc --noEmit && npm run build`.
3. `rust-checks`: depends on `web-build` artifact (`calma/web/dist`), runs `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`, and `cargo audit` (installed via `rustsec/audit-check` or `cargo-audit`).

- [ ] **Step 5: Verify workspace compiles cleanly**

Run: `cargo check --manifest-path calma/Cargo.toml --workspace`
Expected: `Finished` with 0 errors and 0 warnings.

- [ ] **Step 6: Commit**

```bash
git add .github/workflows/ci.yml calma/
git commit -m "chore(calma): scaffold 5-crate Rust workspace, versions.toml, dev compose, and CI"
```

---

### Task 2: Config Fail-Closed Validation, Redaction & AES-256-GCM Secret Encryption (`calma-core`)

**Files:**
- Create: `calma/crates/calma-core/src/error.rs`
- Create: `calma/crates/calma-core/src/redaction.rs`
- Create: `calma/crates/calma-core/src/crypto.rs`
- Create: `calma/crates/calma-core/src/config.rs`
- Modify: `calma/crates/calma-core/src/lib.rs`
- Test: `calma/crates/calma-core/tests/core_security_tests.rs`

**Interfaces:**
- Consumes: none
- Produces:
  - `pub enum ErrorCode { Unauthorized, Forbidden, NotFound, Conflict, HeadMoved, SyncAlreadyRunning, ValidationError, QueryNotReadOnly, QueryTimeout, ByteLimitExceeded, SecretDecryptionFailed, SchemaDrift, RateLimited, UpstreamError }`
  - `pub struct ApiError { pub status: u16, pub code: ErrorCode, pub message: String, pub details: Option<serde_json::Value> }`
  - `pub struct SecretString(String)` — `Debug` and `Display` ALWAYS print `"[REDACTED]"`; explicit `expose(&self) -> &str`.
  - `pub struct EncryptedSecret { pub ciphertext: Vec<u8>, pub nonce: [u8; 12], pub key_id: String }`
  - `pub struct SecretCipher` — `from_key_bytes([u8; 32]) -> Self`, `key_id(&self) -> &str`, `encrypt(&self, aad: &str, plaintext: &str) -> Result<EncryptedSecret, ApiError>`, `decrypt(&self, aad: &str, enc: &EncryptedSecret) -> Result<SecretString, ApiError>`
  - `pub enum EnvMode { Development, Production }`
  - `pub struct HostAllowlist` — `parse(raw: &str) -> Result<Self, String>`, `allows_host(&self, host: &str) -> bool`, `allows_ip(&self, ip: std::net::IpAddr) -> bool`
  - `pub struct AppConfig { pub env: EnvMode, pub data_dir: PathBuf, pub port: u16, pub master_key: [u8; 32], pub host_allowlist: Option<HostAllowlist>, pub allowed_origins: Vec<String>, pub session_ttl_secs: u64, pub bootstrap_token: Option<SecretString>, pub shutdown_timeout_secs: u64 }` — `AppConfig::from_env_map(env: &HashMap<String, String>) -> Result<Self, String>` and `AppConfig::from_env() -> Result<Self, String>`

- [ ] **Step 1: Write failing tests covering `FR-3`, `FR-6` (allowlist config), `NFR-1`, `EC-2`, Review Focus #1 & #3**

Create `calma/crates/calma-core/tests/core_security_tests.rs` with tests:
- `prod_rejects_missing_or_short_master_key`: `CALMA_ENV=production` without `CALMA_MASTER_KEY` or with 16-byte key returns `Err` mentioning `CALMA_MASTER_KEY`.
- `prod_rejects_missing_empty_or_malformed_allowlist` *(Review Focus #1)*: `CALMA_ENV=production` with unset, `""`, `", ,"`, or `"10.0.0.1/99"` `CALMA_CONNECTOR_HOST_ALLOWLIST` returns `Err`.
- `dev_generates_master_key_file_with_0600_mode`: `CALMA_ENV=development` with empty temp `CALMA_DATA_DIR` creates `master.key` with Unix permissions `0o600`, and a second `from_env_map` call loads the identical 32-byte key.
- `master_key_parses_both_hex_and_base64`: 64-char hex and 44-char base64 decoding to 32 bytes both succeed and produce identical `key_id` (16-char lowercase hex = first 8 bytes of SHA-256).
- `aes_gcm_roundtrip_random_nonce_and_aad_binding` *(Review Focus #3)*: encrypting `"s3cr3t-pg-pass"` twice with AAD `"conn-1"` yields distinct 12-byte nonces and distinct ciphertexts; decrypting with AAD `"conn-2"` returns `ErrorCode::SecretDecryptionFailed` (status 500) and error message does NOT contain `"s3cr3t-pg-pass"`.
- `wrong_key_returns_secret_decryption_failed_without_leak` *(`EC-2`, Review Focus #3)*: decrypting with a different 32-byte key returns `ErrorCode::SecretDecryptionFailed` and `format!("{:?}", err)` contains neither plaintext nor hex key bytes.
- `secret_string_redacts_in_debug_and_display`: `format!("{:?} {}", SecretString::new("top-secret"), SecretString::new("top-secret"))` equals `"[REDACTED] [REDACTED]"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-core`
Expected: FAIL (modules/types not yet defined).

- [ ] **Step 3: Implement `error.rs`, `redaction.rs`, `crypto.rs`, `config.rs`, and re-export in `lib.rs`**

Implementation notes:
- `crypto.rs`: use `aes_gcm::{Aes256Gcm, KeyInit, aead::{Aead, Payload}}` with `rand::rngs::OsRng` for 12-byte nonce; compute `key_id = hex::encode(&Sha256::digest(key)[..8])`; bind `aad.as_bytes()` in `Payload { msg, aad }`.
- `config.rs`: parse `CALMA_CONNECTOR_HOST_ALLOWLIST` entries as `ipnet::IpNet`, bare `IpAddr`, or valid lowercase hostname (reject empty/whitespace-only or invalid CIDR prefixes); on Unix set `Permissions::from_mode(0o600)` when creating `CALMA_DATA_DIR/master.key`. Never fall back to plaintext or `'****'`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-core`
Expected: PASS (all 7 tests green).

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-core/
git commit -m "feat(core): add fail-closed config, host allowlist, redaction, and AES-256-GCM crypto"
```

---

### Task 3: SQLite WAL Store, Repository Traits, Migrations & Online Backup (`calma-store`)

**Files:**
- Create: `calma/crates/calma-store/migrations/0001_m1_core.sql`
- Create: `calma/crates/calma-store/src/models.rs`
- Create: `calma/crates/calma-store/src/traits.rs`
- Create: `calma/crates/calma-store/src/sqlite.rs`
- Modify: `calma/crates/calma-store/src/lib.rs`
- Test: `calma/crates/calma-store/tests/sqlite_store_tests.rs`

**Interfaces:**
- Consumes: `calma_core::{ApiError, EncryptedSecret}`
- Produces:
  - `pub enum UserRole { Admin, Editor, Viewer }` (`as_str()`, `FromStr`)
  - `pub struct User { pub id: String, pub email: String, pub name: String, pub password_hash: String, pub role: UserRole, pub disabled: bool, pub created_at: String, pub updated_at: String }`
  - `pub struct Session { pub id: String, pub user_id: String, pub expires_at: String, pub created_at: String }`
  - `pub struct AuditEvent { pub id: String, pub actor_id: Option<String>, pub action: String, pub target_type: String, pub target_id: Option<String>, pub details_json: Option<String>, pub created_at: String }`
  - `pub struct ConnectorRecord` (exact columns from Spec 01 v2 `connectors` table: `id`, `name`, `connector_type`, `host`, `port`, `database_name`, `schema_name`, `username`, `password_ciphertext`, `password_nonce`, `key_id`, `tls`, `status`, `last_error`, `last_tested_at`, `created_by`, `created_at`, `updated_at`)
  - `pub struct PublishedDashboardSummary { pub id: String, pub name: String, pub published_commit_id: Option<String>, pub updated_at: String }`
  - Async repository traits (`UserRepo`, `SessionRepo`, `AuditRepo`, `ConnectorRepo`, `DashboardReadRepo`) designed for future PostgreSQL implementation (`FR-2`).
  - `pub struct SqliteStore` — `connect(db_path: &Path) -> Result<Self, ApiError>`, `ping(&self) -> Result<(), ApiError>`, `backup_to(&self, output: &Path) -> Result<(), ApiError>` (`VACUUM INTO`), `close(&self)` (closes `sqlx::SqlitePool` cleanly on shutdown), implementing all repository traits.

- [ ] **Step 1: Write failing tests covering `FR-2`, `EC-8`, `NFR-11` (backup), Review Focus #5**

Create `calma/crates/calma-store/tests/sqlite_store_tests.rs` with tests:
- `migrations_idempotent_and_wal_pragmas_enabled` *(`FR-2`, `EC-8`)*: opening `SqliteStore` twice on the same file succeeds, `PRAGMA journal_mode` returns `"wal"`, `PRAGMA foreign_keys` returns `1`, `PRAGMA busy_timeout` returns `5000`, and `ping()` succeeds.
- `user_session_cascade_and_revoke_all`: creating a user + 2 sessions, calling `revoke_user_sessions(user_id)` deletes both sessions; deleting a user cascades sessions via FK.
- `connector_stores_ciphertext_nonce_and_key_id`: inserting a `ConnectorRecord` with encrypted password bytes persists ciphertext, 12-byte nonce, and `key_id`, and `list_connectors()` returns them intact.
- `online_backup_vacuum_into_passes_integrity_check` *(`NFR-11`, `AC-1`, Review Focus #5)*: after inserting users and audit events (leaving WAL active), `backup_to(&dest)` creates a standalone DB where `PRAGMA integrity_check` returns `"ok"` and all rows are readable; calling `backup_to` on an already-existing file returns `ErrorCode::ValidationError` rather than silently corrupting it.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-store`
Expected: FAIL (types/migrations not yet defined).

- [ ] **Step 3: Write `0001_m1_core.sql` matching Spec 01 v2 Data Models verbatim**

Create `calma/crates/calma-store/migrations/0001_m1_core.sql` creating `users`, `sessions`, `audit_events`, `connectors`, `data_source_tables`, and `dashboards` (with `published_commit_id` nullable) matching column names, types, `CHECK` constraints, and `FOREIGN KEY` constraints from Spec 01 v2 Data Models.

- [ ] **Step 4: Implement `models.rs`, `traits.rs`, `sqlite.rs`, and `lib.rs`**

Implementation notes:
- Configure `SqliteConnectOptions::new().filename(db_path).create_if_missing(true).journal_mode(SqliteJournalMode::Wal).foreign_keys(true).busy_timeout(Duration::from_millis(5000))`.
- Run `sqlx::migrate!("./migrations").run(&pool)` inside `SqliteStore::connect`.
- In `backup_to(output)`: reject if `output.exists()` (`ValidationError`), ensure parent dir exists, execute `sqlx::query("VACUUM INTO ?").bind(output_str).execute(&self.pool)`.

- [ ] **Step 5: Run tests to verify they pass**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-store`
Expected: PASS (all 4 tests green).

- [ ] **Step 6: Commit**

```bash
git add calma/crates/calma-store/
git commit -m "feat(store): add SQLite WAL store, repo traits, M1 migrations, and online backup"
```

---

### Task 4: Auth Primitives — `argon2id`, Opaque Sessions, Rate Limiter & CSRF Guard (`calma-auth`)

**Files:**
- Create: `calma/crates/calma-auth/src/password.rs`
- Create: `calma/crates/calma-auth/src/session.rs`
- Create: `calma/crates/calma-auth/src/rate_limit.rs`
- Create: `calma/crates/calma-auth/src/csrf.rs`
- Create: `calma/crates/calma-auth/src/rbac.rs`
- Modify: `calma/crates/calma-auth/src/lib.rs`
- Test: `calma/crates/calma-auth/tests/auth_primitives_tests.rs`

**Interfaces:**
- Consumes: `calma_core::{ApiError, ErrorCode}`, `calma_store::UserRole`
- Produces:
  - `pub fn normalize_email(raw: &str) -> String` (`raw.trim().to_ascii_lowercase()`)
  - `pub fn hash_password(password: &str) -> Result<String, ApiError>` (`argon2id`: m = 19456 KiB, t = 2, p = 1)
  - `pub fn verify_password(password: &str, phc_hash: &str) -> bool`
  - `pub struct IssuedToken { pub raw_cookie_value: String, pub token_sha256: String }` — `generate_session_token() -> IssuedToken`, `hash_session_token(raw: &str) -> String`
  - `pub const SESSION_COOKIE_NAME: &str = "calma_session"`
  - `pub struct LoginRateLimiter` — `new(max_failures: usize, window_secs: u64) -> Self`, `check(&self, email: &str, ip: IpAddr, now: Instant) -> Result<(), u64>` (returns `Err(retry_after_secs)` when blocked), `record_failure(&self, email: &str, ip: IpAddr, now: Instant)`, `clear_email(&self, email: &str)`
  - `pub fn verify_csrf_origin(method: &http::Method, headers: &http::HeaderMap, server_host: Option<&str>, allowed_origins: &[String]) -> Result<(), ApiError>`
  - `pub fn require_role(actual: UserRole, allowed: &[UserRole]) -> Result<(), ApiError>`

- [ ] **Step 1: Write failing tests covering `FR-4`, `NFR-1`, `EC-9`, `EC-12`, Review Focus #2**

Create `calma/crates/calma-auth/tests/auth_primitives_tests.rs` with tests:
- `argon2id_hash_meets_nfr1_params_and_verifies`: PHC hash starts with `$argon2id$v=19$m=19456,t=2,p=1$`, verifies matching password, rejects wrong password.
- `opaque_session_token_is_random_and_sha256_hashed`: two tokens differ; `hash_session_token(&tok.raw_cookie_value) == tok.token_sha256`; hex length is 64.
- `rate_limiter_blocks_sixth_failure_by_email_or_ip_case_insensitive` *(`EC-12`, Review Focus #2)*: 5 failures for `"Ops@Example.com "` allow attempts 1–5; 6th check for `"ops@example.com"` (even from new IP) returns `Err(retry_after > 0)`; 6th check from same IP for a different email also returns `Err(retry_after > 0)`; after `window_secs` elapses, check returns `Ok(())`.
- `csrf_blocks_missing_or_foreign_origin_on_mutating_methods` *(`EC-9`)*: `GET` without `Origin`/`Referer` passes; `POST`/`PATCH`/`DELETE` without both headers fails with `403 FORBIDDEN`; matching `Origin` (`http://localhost:8080` matching `Host: localhost:8080`) or listed in `CALMA_ALLOWED_ORIGINS` passes; `Referer` fallback passes when `Origin` absent and origin matches; cross-site `Origin: https://evil.example` fails with `403`.
- `rbac_enforces_role_matrix`: `require_role(Viewer, &[Admin, Editor])` returns `403 FORBIDDEN`; `Admin` passes `&[Admin]`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-auth`
Expected: FAIL (modules not yet defined).

- [ ] **Step 3: Implement `password.rs`, `session.rs`, `rate_limit.rs`, `csrf.rs`, `rbac.rs`, and `lib.rs`**

Implementation notes:
- `password.rs`: use `argon2::{Argon2, Algorithm::Argon2id, Version::V0x13, Params::new(19_456, 2, 1, None)}`.
- `rate_limit.rs`: wrap `HashMap<String, VecDeque<Instant>>` and `HashMap<IpAddr, VecDeque<Instant>>` in `std::sync::Mutex`, normalizing emails with `normalize_email`, pruning expired timestamps older than `window_secs`, returning remaining seconds as `Retry-After`.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-auth`
Expected: PASS (all 5 tests green).

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-auth/
git commit -m "feat(auth): add argon2id, opaque sessions, login rate limiter, CSRF, and RBAC"
```

---

### Task 5: Axum Control-Plane API — Health, Bootstrap, Auth, Users, RBAC & Encrypted Connectors (`calma-api`)

**Files:**
- Create: `calma/crates/calma-api/src/state.rs`
- Create: `calma/crates/calma-api/src/middleware.rs`
- Create: `calma/crates/calma-api/src/routes/mod.rs`
- Create: `calma/crates/calma-api/src/routes/health.rs`
- Create: `calma/crates/calma-api/src/routes/auth.rs`
- Create: `calma/crates/calma-api/src/routes/users.rs`
- Create: `calma/crates/calma-api/src/routes/connectors.rs`
- Create: `calma/crates/calma-api/src/routes/dashboards.rs`
- Create: `calma/crates/calma-api/src/routes/rbac_stubs.rs`
- Modify: `calma/crates/calma-api/src/lib.rs`
- Test: `calma/crates/calma-api/tests/m1_api_tests.rs`

**Interfaces:**
- Consumes: `calma_core::{AppConfig, SecretCipher, ApiError, ErrorCode, EnvMode}`, `calma_store::{SqliteStore, UserRepo, SessionRepo, AuditRepo, ConnectorRepo, DashboardReadRepo, UserRole}`, `calma_auth::{normalize_email, hash_password, verify_password, generate_session_token, hash_session_token, SESSION_COOKIE_NAME, LoginRateLimiter, verify_csrf_origin, require_role}`
- Produces:
  - `pub struct AppState` (cloneable `Arc`-backed state holding `config`, `store`, `cipher`, `rate_limiter`, `bootstrap_token_hash: Option<String>`)
  - `pub fn build_api_router(state: AppState) -> axum::Router` — mounts `/api/v1/*` routes plus JSON `404 NOT_FOUND` fallback for unmatched `/api/v1/*` paths.

**Routes implemented in M1 (matching Spec 01 v2 API Contracts verbatim):**
- `GET /api/v1/health` → `{ status, db, version }`
- `POST /api/v1/auth/bootstrap` → creates first `admin` only when `users` is empty and `bootstrapToken` matches one-time startup token (`FR-5`)
- `POST /api/v1/auth/login` → checks `LoginRateLimiter`, verifies non-disabled user + `argon2id`, sets `Set-Cookie: calma_session=<tok>; HttpOnly; SameSite=Lax; Path=/` (`+ ; Secure` in production), logs `auth.login` to `audit_events` (`FR-4`)
- `POST /api/v1/auth/logout` → revokes session in SQLite, clears cookie (`FR-4`)
- `GET /api/v1/auth/me` → returns `UserDto` (`FR-4`)
- `GET /api/v1/users`, `POST /api/v1/users`, `PATCH /api/v1/users/:id` (`admin` only; `disabled: true` revokes all user sessions immediately, `FR-4`)
- `GET /api/v1/connectors`, `POST /api/v1/connectors` (`admin` | `editor` only; when `config.host_allowlist` is `Some(...)`, checks resolved IPs via `tokio::net::lookup_host` and rejects disallowed hosts with `400 VALIDATION_ERROR`; encrypts password with `SecretCipher` using connector ID as AAD, logs `connector.create` to `audit_events`, returns `ConnectorDto` with `hasPassword: boolean` and NO password field — `FR-3`, `FR-6`, `AC-2`)
- `GET /api/v1/dashboards` (`viewer` allowed; returns only rows with `published_commit_id IS NOT NULL` for `viewer`, `AC-4`)
- M2–M4 RBAC-gated route boundaries (`POST /api/v1/query/execute`, `POST /api/v1/sync-pipelines`, `GET /api/v1/commits`, `POST /api/v1/commits`): enforce auth (`401`) and RBAC (`viewer` → `403 FORBIDDEN`, `AC-4 auth part`); return explicit `501` JSON error for `admin`/`editor` until M2–M4 implement them.

- [ ] **Step 1: Write failing integration tests for `AC-2` (secret storage + API), `AC-3`, `AC-4 (auth)`, `EC-9`, `EC-12`, Review Focus #2, #4, #5**

Create `calma/crates/calma-api/tests/m1_api_tests.rs` (running directly against real `SqliteStore` in a temp dir + `tower::ServiceExt::oneshot`, zero mocks) with tests:
- `ac_02_connector_encrypts_password_and_omits_plaintext_in_api`: admin creates `postgres` connector with `"s3cr3t-pg-pass"` → raw SQLite query on `connectors` confirms `"s3cr3t-pg-pass"` is absent, `password_nonce` is 12 bytes, `key_id` is non-empty, `audit_events` has `connector.create`; `GET /api/v1/connectors` returns `hasPassword: true` and no `password` key.
- `ac_03_empty_users_rejects_legacy_admin_and_allows_bootstrap`: on empty DB, `GET /api/v1/connectors` and `POST /api/v1/auth/login` with `admin@lentera.io` / `admin123` return `401`; `POST /api/v1/auth/bootstrap` with valid one-time token succeeds, then `POST /api/v1/auth/login` sets `HttpOnly` cookie and `GET /api/v1/auth/me` returns `role: "admin"`.
- `ac_04_viewer_rbac_enforcement`: admin creates a `viewer` user; viewer gets `200` on `GET /api/v1/dashboards` (returning only published dashboards) and `403 FORBIDDEN` on `POST /api/v1/query/execute`, `POST /api/v1/connectors`, `POST /api/v1/sync-pipelines`, `GET /api/v1/commits`, `POST /api/v1/commits`, and `GET /api/v1/users`.
- `ec_09_csrf_rejects_missing_or_mismatched_origin`: authenticated `POST /api/v1/connectors` without `Origin`/`Referer` or with `Origin: https://evil.test` returns `403 FORBIDDEN`; with matching `Origin` returns `201`.
- `ec_12_login_brute_force_returns_429_with_retry_after`: 5 bad logins return `401`; 6th login (even with the correct password and uppercase email variant — Review Focus #2) returns `429` with `code: "RATE_LIMITED"` and `Retry-After` header.
- `disabled_user_sessions_revoked_immediately` *(Review Focus #4)*: admin disables an active editor via `PATCH /api/v1/users/:id { "disabled": true }` → editor's existing session cookie immediately gets `401` on `GET /api/v1/auth/me` and fresh login gets `401`.
- `unknown_api_route_returns_json_404` *(Review Focus #5)*: `GET /api/v1/does-not-exist` returns `404` with `Content-Type: application/json` and `error.code == "NOT_FOUND"`.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-api`
Expected: FAIL (`build_api_router` / routes not yet implemented).

- [ ] **Step 3: Implement `state.rs`, `middleware.rs`, and route modules**

Implementation notes:
- `middleware.rs`: request-ID + structured `tracing::info!` JSON fields (`request_id`, `user_id`, `method`, `path`, `status`, `duration_ms` — `NFR-6`); `AuthUser` extractor that validates cookie SHA-256 against `sessions` (checking `expires_at > now` and `!user.disabled`) and rejects all protected routes with `401` when `users` is empty (`FR-5`).
- Enforce `verify_csrf_origin` on all mutating cookie-authenticated endpoints (`POST`, `PATCH`, `PUT`, `DELETE`, excluding unauthenticated `POST /api/v1/auth/login` and `POST /api/v1/auth/bootstrap`).
- Never log request passwords, cookie tokens, or decrypted secrets (`NFR-1`).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-api`
Expected: PASS (all 7 integration tests green against real SQLite).

- [ ] **Step 5: Commit**

```bash
git add calma/crates/calma-api/
git commit -m "feat(api): add M1 auth, bootstrap, users, RBAC, CSRF, and encrypted connector routes"
```

---

### Task 6: Embedded Vite/React 19 SPA Shell (`calma/web/`)

**Files:**
- Create: `calma/web/package.json`
- Create: `calma/web/tsconfig.json`
- Create: `calma/web/vite.config.ts`
- Create: `calma/web/index.html`
- Create: `calma/web/src/main.tsx`
- Create: `calma/web/src/index.css`
- Create: `calma/web/src/api.ts`
- Create: `calma/web/src/App.tsx`

**Interfaces:**
- Consumes: `/api/v1/health`, `/api/v1/auth/me`, `/api/v1/auth/login`, `/api/v1/auth/logout`, `/api/v1/auth/bootstrap`, `/api/v1/users` (same-origin cookie requests with `credentials: "include"`).
- Produces: Static production bundle in `calma/web/dist/` (`index.html` + hashed JS/CSS assets) ready to be embedded by `calma-cli` via `rust-embed` (`FR-1`, `NFR-5`).

- [ ] **Step 1: Initialize Vite + React 19 + TypeScript + Tailwind 4 project**

Create `calma/web/package.json`, `tsconfig.json`, `vite.config.ts`, `index.html` (title `Calma`), and `src/index.css`. Keep dependencies minimal (React 19, Vite, TypeScript, Tailwind 4 — add ECharts/CodeMirror/ReactFlow only when M2/M4 need them per YAGNI).

- [ ] **Step 2: Implement minimal English SPA shell (`api.ts`, `App.tsx`)**

Implement:
- `api.ts`: typed `fetch` wrapper (`credentials: "include"`) for `health`, `me`, `bootstrap`, `login`, `logout`, and `listUsers`.
- `App.tsx`: English UI cleanly laid out at `>= 1280x720` (`NFR-8`):
  - Checks `GET /api/v1/auth/me` on mount.
  - Unauthenticated view: clean Sign In form (`email`, `password`) with toggle to First-Run Admin Bootstrap (`bootstrapToken`, `name`, `email`, `password`).
  - Authenticated shell: top bar showing `Calma`, user email, role badge (`admin` / `editor` / `viewer`), Sign Out button, health status indicator (`GET /api/v1/health`), and admin Users list panel (for `admin` role).

- [ ] **Step 3: Install, typecheck, and build static `dist/`**

Run: `cd calma/web && npm install && npx tsc --noEmit && npm run build`
Expected: 0 TypeScript errors and `calma/web/dist/index.html` emitted cleanly.

- [ ] **Step 4: Configure `.gitignore`, keep `calma/web/dist/.gitkeep`, and commit**

Append `calma/target/`, `calma/web/node_modules/`, `calma/web/dist/*`, and `!calma/web/dist/.gitkeep` to `.gitignore`, and create `calma/web/dist/.gitkeep` so `rust-embed`'s `#[folder = "../../web/dist/"]` always resolves on a fresh checkout while CI and local builds populate `dist/` via `npm run build`.

```bash
git add .gitignore calma/web/
git commit -m "feat(web): add minimal Vite React 19 TypeScript SPA shell for M1"
```

---

### Task 7: Single-Binary CLI (`calma-cli`), `rust-embed` SPA Serving, Graceful Shutdown & Full M1 Exit Gate

**Files:**
- Create: `calma/crates/calma-cli/src/cli.rs`
- Create: `calma/crates/calma-cli/src/embed.rs`
- Create: `calma/crates/calma-cli/src/server.rs`
- Modify: `calma/crates/calma-cli/src/main.rs`
- Test: `calma/crates/calma-cli/tests/m1_cli_e2e.rs`

**Interfaces:**
- Consumes: `calma_core::{AppConfig, SecretCipher, EnvMode}`, `calma_store::{SqliteStore, UserRepo, UserRole}`, `calma_auth::{hash_password, normalize_email}`, `calma_api::{AppState, build_api_router}`
- Produces: Standalone executable `calma`:
  - `calma serve [--role all|api|worker] [--port <u16>]` (`FR-1`, `NFR-5`, `NFR-6`, `NFR-11`)
  - `calma bootstrap-admin --email <email> --password <password> [--name <name>]` (`FR-5`, `AC-3`)
  - `calma backup --output <path>` (`NFR-11`, `AC-1`)

- [ ] **Step 1: Write failing black-box CLI/binary E2E tests covering `AC-1`, `AC-2 (startup)`, `AC-3 (CLI)`, Review Focus #5**

Create `calma/crates/calma-cli/tests/m1_cli_e2e.rs` spawning the real compiled `env!("CARGO_BIN_EXE_calma")` binary against a fresh `TempDir` (`CALMA_DATA_DIR`):
- `ac_01_single_binary_startup_spa_backup_and_graceful_sigterm`:
  - Starts `calma serve --role all --port <ephemeral_port>` with valid `CALMA_MASTER_KEY` and `CALMA_CONNECTOR_HOST_ALLOWLIST`.
  - Polls `GET /api/v1/health` → HTTP `200`, body `{"status":"ok","db":"ok",...}`.
  - Requests `GET /` → HTTP `200`, `Content-Type` contains `text/html`, body contains `<title>Calma</title>`.
  - Requests `GET /dashboards/123` (SPA client route) → HTTP `200` `text/html`; requests `GET /api/v1/nonexistent` → HTTP `404` `application/json` *(Review Focus #5)*.
  - Runs `calma backup --output <tmp>/calma-backup.db` while `calma serve` is running → exits `0`, opening `<tmp>/calma-backup.db` with `sqlx` and running `PRAGMA integrity_check` returns `"ok"`.
  - Sends `SIGTERM` to `calma serve` → exits with code `0` within 10 seconds.
- `ac_02_prod_fail_closed_exits_nonzero_without_binding`:
  - Runs `calma serve` with `CALMA_ENV=production` and missing `CALMA_MASTER_KEY` → exits non-zero quickly, stderr mentions `CALMA_MASTER_KEY`.
  - Runs `calma serve` with `CALMA_ENV=production`, valid `CALMA_MASTER_KEY`, and missing `CALMA_CONNECTOR_HOST_ALLOWLIST` → exits non-zero quickly, stderr mentions `CALMA_CONNECTOR_HOST_ALLOWLIST`.
- `ac_03_cli_bootstrap_admin_and_login_flow`:
  - Runs `calma bootstrap-admin --email ops@example.com --password StrongPass!2026` → exits `0`; running a second time when `users` is non-empty fails with a clear error (no silent overwrite).
  - Starts `calma serve`, logs in via `POST /api/v1/auth/login` → `200` + `HttpOnly` cookie; `GET /api/v1/auth/me` returns `role == "admin"`.
- `worker_role_does_not_bind_http_and_shuts_down_on_sigterm`:
  - Starts `calma serve --role worker` → initializes SQLite WAL without binding HTTP port and exits `0` on `SIGTERM`.

- [ ] **Step 2: Run E2E tests to verify they fail**

Run: `cargo test --manifest-path calma/Cargo.toml -p calma-cli`
Expected: FAIL (CLI commands/server not yet implemented).

- [ ] **Step 3: Implement `cli.rs`, `embed.rs`, `server.rs`, and `main.rs`**

Implementation notes:
- `main.rs`: initialize `tracing_subscriber::fmt().json().with_env_filter(...).init()` (`NFR-6`); handle `bootstrap-admin` (fails if `users` non-empty, hashes password with `argon2id`, inserts `admin`), `backup` (calls `SqliteStore::backup_to`), and `serve`.
- `embed.rs`: `#[derive(RustEmbed)] #[folder = "../../web/dist/"] struct WebAssets;` serving static assets with `mime_guess` and falling back to `index.html` ONLY for non-`/api/` paths.
- `server.rs`: when `--role all` or `--role api`, combine `build_api_router(state)` with embedded SPA fallback, print one-time `bootstrap_token` once to stdout if `users` is empty and `CALMA_BOOTSTRAP_TOKEN` was not explicitly provided (`FR-5`), bind `TcpListener`, and wire `axum::serve(...).with_graceful_shutdown(shutdown_signal())` + `tokio::time::timeout(Duration::from_secs(config.shutdown_timeout_secs), ...)` followed by `store.close().await`.

- [ ] **Step 4: Run full M1 verification suite (TDD Green + SDLC CI Gate)**

Run:
```bash
cd calma/web && npx tsc --noEmit && npm run build
cd ..
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo audit
```
Expected:
- All unit, API integration, and CLI E2E tests PASS (`AC-1`, `AC-2`, `AC-3`, `AC-4 auth`, `EC-2`, `EC-8`, `EC-9`, `EC-12`).
- `cargo fmt --check`, `cargo clippy -D warnings`, and `cargo audit` report 0 errors and 0 Critical/High advisories.

- [ ] **Step 5: Verify release binary self-containment (`NFR-5`) and commit**

Run: `cargo build --manifest-path calma/Cargo.toml --release && ls -lh calma/target/release/calma`
Expected: single `calma` executable emitted with zero runtime dependency on Node.js.

```bash
git add calma/crates/calma-cli/
git commit -m "feat(cli): ship Calma M1 single binary with embedded SPA, backup, and graceful shutdown"
```
