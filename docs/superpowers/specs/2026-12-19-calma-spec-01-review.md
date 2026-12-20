# Calma Spec 01 — Review Report (v1 → v2)

- **Reviewer:** Claude (Opus 5.5) & Antigravity, requested by rasridho06
- **Date:** 2026-12-19 (Updated & Approved: 2026-12-20)
- **Reviewed documents:**
  - `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice.md` (v1, now marked *Superseded*)
  - `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md` (revised in place to Revision 3, *Approved*)
- **Result:**
  - `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` (*Approved*)
  - `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.id.md` (*Disetujui*, paritas 1:1 Bahasa Indonesia)
- **Context source:** Antigravity/Paseo session `cec2de1a-87e8-4419-9e9c-b197b09cac9d` (grill-me Q1–Q17, naming, spec writing)

---

## 1. Ringkasan

Secara struktur, Spec 01 v1 sudah lengkap: `spec_validator.py --strict` memberi skor **100/100** (dijalankan 2026-12-19). Tetapi validator itu hanya mengecek keberadaan bagian (Context, FR, NFR, AC, dan seterusnya), bukan kebenaran teknisnya.

Review isi menemukan **21 temuan di Spec 01** (1 Critical, 5 High, 12 Medium, 3 Low) dan **7 temuan di roadmap**, plus satu proposal. Masalah terberat ada di empat area:

1. **Keamanan query plane.** Cek AST read-only saja tidak cukup. `SELECT` yang memanggil `url()` atau `pg_read_file()` tetap lolos.
2. **Kebenaran sync.** Baris yang di-commit terlambat bisa hilang permanen. Run bisa terkunci selamanya setelah worker crash.
3. **Isolasi publish.** Mem-publish satu dashboard ikut mengubah tampilan dashboard lain yang memakai metric yang sama.
4. **Model data VCS.** HEAD branch tidak dimodelkan, padahal EC-3 bergantung padanya.

Semua temuan sudah ditangani di **v2**, dilengkapi dengan tata kelola **SDLC end-to-end (§7)** dan keputusan pemilik yang sudah dikunci (§8, 2026-12-20). Spec 01 v2 tetap lolos validator **100/100** dan kini berstatus **Approved**.

Definisi severity:

| Severity | Arti |
|---|---|
| Critical | Bisa menyebabkan kebocoran data atau akses di luar wewenang |
| High | Bisa menyebabkan data salah atau hilang, atau sistem macet tanpa jalan keluar |
| Medium | Utang desain yang mahal diperbaiki setelah kode ditulis |
| Low | Celah kelengkapan kontrak atau dokumentasi |

---

## 2. Lingkup, Metode & Bukti

| Langkah | Hasil | Bukti (2026-12-19) |
|---|---|---|
| Membaca transcript session `cec2de1a` | 8 pesan user; keputusan grill-me Q1–Q17 dan nama **Calma**. Session berakhir saat agent menawarkan Opsi A/B/C untuk Spec 02–06; user belum memilih | Paseo `get_agent_activity` + DB Antigravity `89fa70c1-…db` |
| Validator v1 | 100/100, 0 error | `spec_validator.py --file <v1> --strict` |
| Validator v2 | 100/100, 0 error | `spec_validator.py --file <v2> --strict` |
| Verifikasi klaim repo lama | `'****'` di `src/lib/crypto.ts:3,7`; `'admin123'` di `src/lib/auth.ts:5`; `nextRunAt: new Date(Date.now() + 3600_000)` di `src/lib/scheduler/runner.ts:107` | `grep` pada `lentera-bi-platform-source/` |
| Verifikasi nama crate | `calma` belum terpakai (HTTP 404, `crate 'calma' does not exist`) | `curl https://crates.io/api/v1/crates/calma` |
| Pemulihan v1 | v1 diedit in-place pada review sebelumnya, lalu dipulihkan dari `write_file` step 134 transcript Antigravity (613 baris, cocok baris-per-baris dengan file yang dibaca di awal review) | DB Antigravity step 134 |

**Tidak diukur ulang:** angka "29 vulnerabilities (4 Critical, 13 High, 12 Moderate)" berasal dari `npm audit` di session sebelumnya. Angka ini belum dijalankan ulang dalam review ini.

---

## 3. Kelebihan v1 (dipertahankan di v2)

- **Keputusan arsitektur eksplisit.** Q1–Q17 tercatat beserta opsi yang ditolak dan alasannya (roadmap §3, §6).
- **Kebijakan Zero Simulation** menargetkan stub nyata di repo lama: `'****'`, `admin123`, dan scheduler `+1h` (sudah diverifikasi, lihat §2).
- **Tidak meng-clone `dbt-core`.** Kompatibilitas macro dan adapter tetap 100% milik dbt asli.
- **Batas spec yang disiplin.** Out of Scope OS-1 sampai OS-9 mencegah Spec 01 merembet ke dbt, DAG, ML, CDC, atau branching.
- **Kontrak bisa dites.** Kontrak API bertipe TypeScript, data model per tabel, dan AC berformat Given/When/Then dengan angka konkret (25.000 / 25.500 baris).
- **Fondasi keamanan benar arah.** `argon2id`, AES-256-GCM dengan nonce acak, startup fail-closed di production, dan connector dikecualikan dari VCS.
- **Undo/Redo dan commit dipisah** sebagai dua lapisan, jadi tidak setiap drag menjadi commit.

---

## 4. Temuan Spec 01

| ID | Sev. | Area | Temuan di v1 | Skenario gagal | Perbaikan di v2 | Lokasi v2 |
|---|---|---|---|---|---|---|
| F-01 | **Critical** | Security / Query | Read-only hanya dicek lewat AST (`sqlparser`) | Editor mengirim `SELECT * FROM url('http://169.254.169.254/…')` (ClickHouse) atau `SELECT pg_read_file('/etc/passwd')` (PG). Lolos sebagai `SELECT` → SSRF atau baca file server DB | Denylist fungsi per dialek, read-only di level DB (`BEGIN READ ONLY`, `readonly=2`), parse yang menolak jika gagal (fail closed), resolusi tabel yang fail closed | FR-10a, AC-13 |
| F-02 | High | Security | Editor bebas membuat connector ke host mana pun | Endpoint test connector dipakai untuk memindai port jaringan internal | `CALMA_CONNECTOR_HOST_ALLOWLIST` wajib diset (fail-closed) di `CALMA_ENV=production`, dicek setelah resolusi DNS | FR-6, AC-2, EC-13 |
| F-03 | High | Sync | Window incremental `>= last_cursor_value` tanpa lookback | Transaksi PG yang panjang meng-commit baris dengan `updated_at < cursor` setelah run selesai → baris itu tidak pernah ter-sync | `cursorLookback` (default 5 menit untuk timestamp), `cursorSafetyLag`, penghitung `rows_skipped_null_cursor` | FR-12, AC-14 |
| F-04 | High | Sync / Ops | Tidak ada lease atau heartbeat worker | Worker di-`SIGKILL` saat `running` → run tidak pernah selesai → setiap trigger mendapat `409` selamanya | FR-19: heartbeat, recovery `WORKER_LOST`, klaim run dengan `UPDATE` atomik, partial unique index | FR-19, AC-14, `sync_runs` |
| F-05 | High | BI | `published_commit_id` disimpan per aset | Dashboard A dan B memakai Metric GMV. Publish A ikut mengubah GMV yang dilihat viewer B | Publish dikunci per dashboard; viewer me-resolve semua dependensi dari tree commit yang di-pin | FR-15, AC-15 |
| F-06 | High | Data model VCS | Tidak ada tabel HEAD branch, padahal EC-3 mengembalikan `headCommitId` | Implementer harus menebak sumber kebenaran HEAD → race saat commit | Tabel `workspace_branches` + `BEGIN IMMEDIATE` | Data Models, EC-3 |
| F-07 | Medium | Sync | `_calma_version` = "epoch-ms/sequence" (ambigu) | Clock mundur, atau dua run dalam ms yang sama → versi lama menang saat dedup | `run_seq` monoton per pipeline dari SQLite | FR-11, `sync_runs.run_seq` |
| F-08 | Medium | Sync | Hard delete di sumber tidak dibahas; engine target tidak menyiapkan penanda delete | Data target menyimpang diam-diam. Spec 05 CDC harus membuat ulang tabel karena engine tidak bisa di-`ALTER` | Batasan didokumentasikan, `deletesPropagated: false`, engine dua argumen `ReplacingMergeTree(_calma_version, _calma_is_deleted)` sejak hari pertama (ClickHouse 24.8 LTS) | FR-11, AC-8, EC-11 |
| F-09 | Medium | Sync | `EXCHANGE TABLES` diasumsikan selalu ada; nama staging `_calma_staging` bersama; snapshot tidak konsisten | Gagal di database non-`Atomic`; tabrakan staging antar pipeline; full snapshot membaca data campuran | Cek prasyarat `Atomic`; staging per run; transaksi `REPEATABLE READ` | FR-12, EC-14 |
| F-10 | Medium | Sync | Tipe tak didukung dan `NUMERIC` tanpa presisi tidak didefinisikan | Kolom array/enum atau `NUMERIC` tak terbatas gagal saat run, atau terpotong diam-diam | Ditolak saat pipeline dibuat (`excludeColumns` untuk opt-out); `NUMERIC` tanpa presisi → `String` dan terlihat di preview | FR-11, FR-13 |
| F-11 | Medium | VCS storage | `snapshot_json` workspace penuh disimpan per commit | Ukuran tumbuh sebanding *jumlah aset × jumlah commit* (analisis, belum diukur) → berisiko melanggar NFR-2 | Content-addressed `asset_blobs` + `commit_tree_entries` | FR-17, Data Models |
| F-12 | Medium | VCS UX | Setiap parent yang basi langsung `409 HEAD_MOVED` | Dua editor mengedit chart berbeda → salah satu selalu ditolak | Cek optimistik per aset via `baseBlobHash`; edit yang tidak bertabrakan di-fast-forward | FR-17, EC-3, AC-15 |
| F-13 | Medium | VCS | JSON pointer berbasis indeks array | Mengurutkan ulang widget membuat blame semua field pindah ke commit terakhir | JSON kanonik (urutan key RFC 8785) + array dikunci ID (`/layout/<chartId>/w`) | FR-17, AC-12 |
| F-14 | Medium | Security | SQL hasil komposisi (Dataset `sql`, Metric `expression`/`filterSql`) tidak dijaga | `expression: "SUM(x)) ; DROP …"` dieksekusi saat viewer membuka dashboard | Guard yang sama dijalankan saat commit dan sebelum setiap eksekusi chart-data | FR-10a(5), AC-13 |
| F-15 | Medium | Auth | Tidak ada rate limit login, TTL sesi, atau disable user; CSRF hanya aktif jika dikonfigurasi | Brute force password; sesi user yang keluar tidak bisa dicabut; deployment default rentan CSRF | Rate limit 5/15 menit → `429`; TTL 12 jam; `PATCH /users/:id` dengan `disabled`; cek Origin aktif default | FR-4, EC-9, EC-12 |
| F-16 | Medium | Secrets | Perilaku key di mode dev tidak didefinisikan; tidak ada `key_id`; tidak ada AAD | Developer tergoda menyimpan plaintext di dev; rotasi key tidak bisa menemukan baris lama; ciphertext bisa dipindah antar baris | `master.key` dibuat otomatis (0600), `key_id` per ciphertext, ID connector dipakai sebagai AAD | FR-3, `connectors.key_id` |
| F-17 | Medium | Scope | 18 FR (keamanan, connector, sync, BI, VCS) tanpa gate antara | Lama sekali sebelum ada bagian yang bisa diverifikasi; scope creep | Milestone M1–M4 dengan AC sebagai syarat lulus | "Delivery Milestones" |
| F-18 | Medium | Testability & SDLC | Zero Simulation tidak punya mekanisme penegakan di CI; tidak ada matriks versi maupun gate operasional | Test diam-diam memakai mock; dukungan versi ClickHouse/PG tidak jelas; backup SQLite WAL rawan korup | NFR-9 (`testcontainers-rs`, `versions.toml`: PG 16 + ClickHouse 24.8 LTS, `docker-compose.dev.yml` untuk DBeaver), NFR-10 (cara ukur NFR-2/NFR-3), NFR-11 (CI/CD SDLC, `calma backup`, graceful shutdown) | NFR-9, NFR-10, NFR-11, AC-1 |
| F-19 | Low | API | Tidak ada endpoint list/patch user, get/patch/delete pipeline, unpublish; jalur tulis aset ambigu | Implementer membuat route CRUD aset yang melewati VCS | Semua tulis aset lewat `POST /commits`; endpoint pelengkap ditambahkan | FR-14, API Contracts |
| F-20 | Low | Integritas | Connector yang masih direferensikan bisa dihapus; viewer bisa melihat dashboard yang belum dipublish; "workspace" tidak didefinisikan | Dataset dan pipeline yatim; viewer melihat judul draft | `409` untuk connector yang masih dipakai; list viewer hanya berisi dashboard terpublish; 1 workspace per instance | FR-6, AC-4, Context |
| F-21 | Low | Scope | Cache, cancel run, dan draft server-side tidak disebut | Ekspektasi tidak jelas saat implementasi | Dinyatakan eksplisit sebagai OS-10 sampai OS-13 | Out of Scope |

---

## 5. Temuan Roadmap (diperbaiki in-place, Revision 2)

| ID | Sev. | Temuan | Perbaikan |
|---|---|---|---|
| R-01 | High | Klaim "single binary, zero runtime" bertentangan dengan dbt dan ML yang butuh Python | Pengecualian ditulis jujur: `uv` dikelola Calma, ada override untuk air-gapped, fitur inti tetap jalan tanpa Python (§2 Goals) |
| R-02 | High | Risiko replication slot CDC tidak disebut. Slot yang tidak dikonsumsi menahan WAL sampai disk PG **sumber** penuh | Guard retensi WAL di baris Spec 05 + tabel risiko §7 |
| R-03 | Medium | "Arrow IPC zero-copy" lintas proses Rust→Python tidak akurat | Diganti "Arrow IPC (memory-mapped)"; disebut bahwa data tetap ditulis sekali (§3, baris Spec 04) |
| R-04 | Medium | Notebook dengan kernel buatan sendiri setara satu produk terpisah | Disarankan memakai `ipykernel` + protokol Jupyter; Calma cukup membangun UI sel dan handoff Arrow |
| R-05 | Medium | Q11 dan crate `calma-auth` menyebut JWT, sedangkan Spec 01 memakai sesi opaque server-side | Diseragamkan: sesi opaque yang bisa dicabut, tanpa JWT |
| R-06 | Low | Artifact `.pkl`/`.joblib` di Model Registry menjalankan kode saat di-load | Hanya artifact hasil run Calma yang boleh di-load (baris Spec 04) |
| R-07 | Low | Angka npm audit dari session lama tampil seperti fakta terkini | Diberi label "harus diukur ulang sebelum dikutip" (§1) |

Catatan: tidak ada salinan terpisah roadmap Revision 1. Perubahannya dibatasi pada baris-baris di atas plus §7 (Top Risks) dan §8 (Open Proposal) yang baru.

---

## 6. Belum Diverifikasi (HIPOTESIS / perlu dicek)

| Item | Status | Cara verifikasi |
|---|---|---|
| Versi ClickHouse minimum yang mendukung `ReplacingMergeTree(ver, is_deleted)` | Dokumentasi terverifikasi (2026-12-20): didukung sejak ClickHouse 23.2/23.3, kompatibel dengan pin `clickhouse/clickhouse-server:24.8` LTS; uji DDL container menyusul di M3 | Jalankan test integrasi AC-8 (`CREATE TABLE ... ReplacingMergeTree(_calma_version, _calma_is_deleted)`) terhadap image `24.8` di `versions.toml` (M3) |
| Apakah `readonly=2` di ClickHouse ikut memblokir table function `url()`/`file()` | Belum diverifikasi. Karena itu v2 tidak bergantung padanya: denylist AST tetap wajib | AC-13 dijalankan terhadap ClickHouse asli |
| Biaya tree ~75 KB per commit pada 500 aset | HIPOTESIS (belum diuji), dihitung dari asumsi ~150 byte per baris | `calma bench seed --assets 500 --commits 2000` (NFR-10) |
| Kelengkapan denylist fungsi PG/ClickHouse di FR-10a | Belum lengkap secara pembuktian; masih daftar awal | Audit katalog `pg_proc` dan `system.table_functions` di versi yang di-pin |
| Default `cursorLookback` 5 menit | Default desain, belum diukur pada workload nyata | Ukur durasi transaksi terpanjang di PG sumber (`pg_stat_activity.xact_start`) |
| Angka 29 vulnerability npm | Dari session sebelumnya, belum diukur ulang | `npm audit --json` di `lentera-bi-platform-source/` |

---

## 7. Penerapan SDLC End-to-End (Software Development Life Cycle)

Seluruh siklus hidup pengembangan perangkat lunak (SDLC) diterapkan pada Spec 01 v2 dari tahap penemuan kebutuhan hingga operasional harian:

| Fase SDLC | Artefak / Mekanisme di Calma Spec 01 | Gate Kelulusan |
|---|---|---|
| **1. Requirements & Discovery** | Audit keamanan/fitur `lentera-bi-platform-source/` + sesi *grill-me* Q1–Q17 (`roadmap.md` §1, §6) | Celah sistem lama terverifikasi (`file:line`), batas scope OS-1–OS-13 terkunci |
| **2. Architecture & Specification** | Spec 01 v2 EN + ID (`FR-1`–`FR-19`, `NFR-1`–`NFR-11`, kontrak TypeScript, skema tabel) | `spec_validator.py --strict` skor **≥ 80** (tercapai **100/100**) |
| **3. Peer & Security Review** | Laporan review ini (`F-01`–`F-21`, `R-01`–`R-07`), fail-closed `CALMA_MASTER_KEY` & `CALMA_CONNECTOR_HOST_ALLOWLIST` di production, guard SQL berlapis (`FR-10a`) | Semua temuan Critical/High tertutup dan keputusan pemilik dikunci (§8) |
| **4. Test Design & Local Dev Env** | Ekstraksi stub test via `test_extractor.py` (`AC-1`–`AC-15`, `EC-1`–`EC-14`), pin `calma/ci/versions.toml` (`postgres:16-alpine`, `clickhouse/clickhouse-server:24.8`), serta `calma/docker-compose.dev.yml` khusus dev | Seluruh stub test gagal di fase awal (TDD *Red*); `calma.db` (SQLite), PG 16, dan ClickHouse 24.8 dapat dibuka langsung di **DBeaver** |
| **5. Incremental TDD Implementation** | Eksekusi bertahap **M1 → M2 → M3 → M4** tanpa mock DB pada pengujian AC (*Zero Simulation*) | Seluruh AC & EC pada milestone aktif hijau (*Green*) sebelum lanjut ke milestone berikutnya |
| **6. CI/CD & Security Audit** | Workflow `.github/workflows/ci.yml` (`NFR-11`): validator spec, typecheck + build `web/`, `cargo fmt --check`, `cargo clippy -- -D warnings`, testcontainers AC/EC, benchmark `NFR-10`, dan `cargo audit` (`NFR-7`) | Pipeline CI hijau 100%, 0 advisory Critical/High di `cargo audit` |
| **7. Deployment, Logging & Operations** | Binary tunggal `calma serve` (`NFR-5`), log audit/sync/VCS di SQLite WAL (`audit_events`, `sync_runs`, `workspace_commits`) + log runtime HTTP JSON (`tracing`, `NFR-6`), online backup konsisten `calma backup --output` (`VACUUM INTO`), serta graceful shutdown `SIGTERM`/`SIGINT` (`NFR-11`, `AC-1`) | Backup lulus `PRAGMA integrity_check = "ok"` saat server aktif; shutdown keluar kode `0` ≤ 10 detik |

---

## 8. Keputusan Pemilik (Dikunci 2026-12-20)

1. **Jadwal penulisan Spec 02–06:** **Opsi A** — ditulis setelah Spec 01 selesai agar implementasi Spec 01 tetap fokus dan temuan nyatanya menjadi masukan langsung bagi Spec 02–06.
2. **Proposal P1 (roadmap §8):** **Disetujui** — Spec 03 (DAG Orchestrator) cukup bergantung pada Spec 01 (task `sync` + `dashboard refresh` lebih dulu; task `dbt` dan `notebook` menyusul saat Spec 02 & Spec 04 selesai), sehingga Spec 02 dan Spec 03 dapat dikerjakan paralel.
3. **Matriks versi (`calma/ci/versions.toml`):** **PostgreSQL 16** (`postgres:16-alpine`) dan **ClickHouse 24.8 LTS** (`clickhouse/clickhouse-server:24.8`). Dengan ClickHouse 24.8 LTS (≥ 23.2), `FR-11` memakai `ReplacingMergeTree(_calma_version, _calma_is_deleted)` sejak hari pertama.
4. **Default keamanan `CALMA_CONNECTOR_HOST_ALLOWLIST`:** **Wajib (fail-closed) di production** (`CALMA_ENV=production`); opsional dengan peringatan log saat startup di mode dev/test agar koneksi Docker lokal tetap praktis.
5. **Database Metadata/Log & Inspeksi Lokal DBeaver:** **Opsi A** — metadata dan log aplikasi (`audit_events`, `sync_runs`, `workspace_commits`) tetap di **SQLite WAL** (`calma.db`), dilengkapi `calma/docker-compose.dev.yml` untuk PostgreSQL 16 & ClickHouse 24.8 lokal sehingga ketiganya dapat dibuka langsung di **DBeaver** tanpa melanggar `NFR-5`.

---

## 9. Langkah Berikut yang Disarankan

1. [x] Pemilik membaca v2, menyetujui penambahan SDLC end-to-end, dan mengunci seluruh keputusan §8 (2026-12-20).
2. [x] Status Spec 01 v2 (EN & ID) dan Roadmap diubah menjadi *Approved* (2026-12-20).
3. [ ] Jalankan `test_extractor.py --file docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md` untuk menghasilkan stub test AC-1 sampai AC-15.
4. [ ] Susun implementation plan untuk **M1 saja** (runtime, SQLite WAL + backup, master key + fail-closed config, auth/RBAC/bootstrap, shell SPA, CI dasar), lalu kerjakan TDD sampai AC-1 sampai AC-4 (bagian auth) lulus terhadap sistem asli.
