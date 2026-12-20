# Calma Spec 01 (v2) — Fondasi & End-to-End Vertical Slice

- **Penulis:** rasridho06 (bersama Antigravity)
- **Tanggal:** 2026-12-19 (Disetujui: 2026-12-20)
- **Status:** Disetujui (Approved)
- **Menggantikan:** `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice.md` (v1)
- **Laporan Review:** `docs/superpowers/specs/2026-12-19-calma-spec-01-review.md`
- **Reviewer:** rasridho06
- **Roadmap Pendamping:** `docs/superpowers/specs/2026-12-19-calma-architecture-roadmap.md`
- **Sumber Asli (EN):** `docs/superpowers/specs/2026-12-19-calma-spec-01-foundation-vertical-slice-v2.md`

---

## Konteks

Calma menggantikan prototipe lama berbasis Next.js/Prisma di `lentera-bi-platform-source/` dengan platform Rust single-binary berlisensi Apache-2.0. Audit pada 2026-12-19 menemukan **29 kerentanan npm aktif** (4 Critical, 13 High, 12 Moderate) di stack lama, autentikasi stub (fallback `admin@lentera.io` / `admin123` di `src/lib/auth.ts`), enkripsi kredensial no-op (`'****'` di `src/lib/crypto.ts`), pengujian konektor database yang disimulasikan, serta record `MergeRequest` yang tidak pernah di-merge.

Spec 01 menghadirkan **vertical slice pertama yang lengkap dan Zero-Simulation** di dalam `calma/`: autentikasi dan enkripsi secret yang nyata, SPA Vite/React 19 tertanam yang dilayani oleh `axum`, konektor nyata (PostgreSQL, ClickHouse melalui HTTP(S) `ArrowStream`, dan file lokal CSV/Parquet multi-tabel melalui Apache DataFusion), query plane SQL read-only yang dijaga, engine sync batch/incremental Arrow asinkron (`PostgreSQL → ClickHouse` `ReplacingMergeTree(_calma_version, _calma_is_deleted)`), builder Dashboard/Chart/Metric dengan isolasi draft/published, serta **Pelacakan Perubahan Dua Lapis (Dual-Layer Change Tracking)** (Undo/Redo draft + commit level workspace yang immutable, structural diff, blame, dan rollback).

Spec 01 mencakup **satu workspace per instance Calma**. Multi-workspace tenancy berada di luar cakupan.

### Milestone Pengiriman

Slice ini cukup besar, sehingga dirilis dalam empat milestone. Masing-masing milestone harus lulus seluruh AC terhadap sistem nyata sebelum milestone berikutnya dimulai. Calma baru dianggap "Spec 01 selesai" setelah M4.

| Milestone | Cakupan | FR | Exit Gate (AC) |
|---|---|---|---|
| **M1 — Runtime & Security Core** | Binary, store SQLite, master key, auth/RBAC, bootstrap, health, shell SPA tertanam | FR-1 – FR-5 | AC-1, AC-2, AC-3, AC-4 (bagian auth) |
| **M2 — Connectors & Query Plane** | Konektor PostgreSQL/ClickHouse/file lokal, upload, SQL terjaga | FR-6 – FR-10 | AC-5, AC-6, AC-7, AC-13 |
| **M3 — Sync Engine** | Antrean asinkron, worker lease, sync batch/incremental, schema drift | FR-11 – FR-13, FR-19 | AC-8, AC-9, AC-14 |
| **M4 — BI Authoring & VCS** | Datasets/Metrics/Charts/Dashboards, publish, Undo/Redo, commit/diff/blame/rollback | FR-14 – FR-18 | AC-4 (penuh), AC-10, AC-11, AC-12, AC-15 |

**Alur Kerja SDLC & Pengembangan Lokal:** Setiap milestone M1–M4 mengikuti gate SDLC end-to-end: (1) Spec Disetujui (`spec_validator.py --strict` ≥ 80) → (2) Ekstraksi Stub Test AC/EC Gagal (`test_extractor.py`, TDD Red) → (3) Implementasi Minimal (TDD Green) → (4) Verifikasi CI Otomatis (`NFR-9`, `NFR-11`) → (5) Verifikasi Operasional Backup & Graceful Shutdown. Metadata control-plane dan log aplikasi (`audit_events`, `sync_runs`, `workspace_commits`, `workspace_asset_changes`) tersimpan di SQLite WAL (`CALMA_DATA_DIR/calma.db`), sedangkan log runtime HTTP memancarkan JSON terstruktur via `tracing` (`NFR-6`). Untuk pengembangan lokal, file khusus dev `calma/docker-compose.dev.yml` menjalankan image PostgreSQL 16 (`localhost:5432`) dan ClickHouse 24.8 LTS (`localhost:8123` / `9000`) yang di-pin di `calma/ci/versions.toml`, sehingga `calma.db`, PostgreSQL, dan ClickHouse semuanya dapat diinspeksi langsung di **DBeaver** tanpa menambah dependensi Docker di production (`NFR-5`).

---

## Kebutuhan Fungsional (Functional Requirements)

### Runtime, Auth & Keamanan Secret
- FR-1: Binary `calma` WAJIB mendukung flag CLI `--role` yang menerima `all` (default), `api`, atau `worker`, dan WAJIB melayani SPA statis Vite/React hasil kompilasi yang ditanam via `rust-embed` dari binary yang sama saat role adalah `all` atau `api`, tanpa dependensi runtime Node.js.
- FR-2: Server WAJIB menginisialisasi metadata store SQLite dalam mode WAL melalui `sqlx` menggunakan repository trait yang dirancang agar memungkinkan implementasi PostgreSQL di masa depan, serta WAJIB menjalankan migrasi skema idempoten secara otomatis saat startup. Baik role `api` maupun `worker` pada Spec 01 berbagi filesystem host yang sama untuk SQLite WAL dan `CALMA_DATA_DIR`.
- FR-3: Server WAJIB mewajibkan encryption key 32-byte dari `CALMA_MASTER_KEY` (base64 atau 64 karakter hex) saat `CALMA_ENV=production` (startup fail-closed jika hilang atau tidak valid), dan WAJIB mengenkripsi seluruh password dan field secret konektor menggunakan `AES-256-GCM` ditambah nonce acak unik 96-bit per record. ID konektor WAJIB diikat sebagai associated data AEAD, sehingga ciphertext yang disalin ke baris lain gagal didekripsi. Setiap baris ciphertext WAJIB menyimpan `key_id` (8 byte pertama dari SHA-256 key dalam format hex) agar command rotasi key di kemudian hari dapat menemukan baris yang masih memakai key lama. Di luar production, jika `CALMA_MASTER_KEY` tidak diset, server WAJIB membuat key sekali ke `CALMA_DATA_DIR/master.key` (file mode `0600`), mencatat peringatan bahwa mode dev sedang aktif, dan tidak pernah fallback ke plaintext atau no-op `'****'`.
- FR-4: Server WAJIB menyediakan autentikasi multi-user menggunakan hashing password `argon2id` dan token sesi server-side yang opaque. Hanya SHA-256 dari token yang disimpan agar sesi dapat dicabut (revoke). Token dikirim melalui cookie `HttpOnly`, `SameSite=Lax` (ditambah flag `Secure` di production). Sesi memiliki TTL absolut (default 12 jam, dapat dikonfigurasi). RBAC WAJIB ditegakkan untuk role `admin`, `editor`, dan `viewer`. Login yang gagal WAJIB dikenai rate-limit per email dan per IP klien (default: 5 kegagalan per 15 menit, lalu HTTP `429` dengan `RATE_LIMITED`; counter in-process dapat diterima di Spec 01). Admin WAJIB dapat melihat daftar user, mengubah role, dan menonaktifkan user. Menonaktifkan user WAJIB langsung mencabut seluruh sesi user tersebut.
- FR-5: Ketika tabel `users` kosong, server WAJIB menolak request ke endpoint terlindungi sampai user `admin` awal dibuat melalui perintah CLI `calma bootstrap-admin` atau endpoint bootstrap first-run eksplisit yang dilindungi token startup sekali pakai (`CALMA_BOOTSTRAP_TOKEN` atau dicetak sekali ke stdout); server TIDAK BOLEH menyertakan password default yang di-hardcode.

### Konektor Nyata & Ingesti File
- FR-6: User dengan role `admin` atau `editor` WAJIB dapat membuat, melihat daftar, memperbarui, menghapus, dan menguji konektor nyata bertipe `postgres`, `clickhouse`, dan `local_file` (CSV/Parquet). Mutasi konektor WAJIB dicatat di `audit_events` (di luar commit VCS workspace). Server TIDAK BOLEH mengembalikan tabel atau kredensial simulasi/demo di respons API mana pun. Saat `CALMA_ENV=production`, `CALMA_CONNECTOR_HOST_ALLOWLIST` (daftar CIDR/hostname dipisahkan koma) WAJIB diset dan tidak kosong saat startup (startup fail-closed jika hilang atau kosong). Kapan pun `CALMA_CONNECTOR_HOST_ALLOWLIST` diset (wajib di production, opsional di dev/test), pembuatan, pembaruan, dan pengujian konektor WAJIB menolak host di luar daftar tersebut dengan memeriksa setiap alamat hasil resolusi DNS sebelum membuka socket (mencegah pemindaian jaringan internal / SSRF). Di luar production, jika `CALMA_CONNECTOR_HOST_ALLOWLIST` tidak diset, host lokal/Docker diizinkan dan server WAJIB mencatat peringatan saat startup. Menghapus konektor yang masih direferensikan oleh Dataset atau Sync Pipeline WAJIB mengembalikan `409 Conflict` yang mencantumkan ID pemblokir.
- FR-7: Menguji konektor `postgres` atau `clickhouse` WAJIB membuka koneksi jaringan nyata (ClickHouse via HTTP(S) `8123`/`8443` menggunakan `reqwest` + `rustls` dan `FORMAT ArrowStream`), memverifikasi kredensial, menemukan skema/tabel/kolom nyata, menyimpan metadata hasil penemuan ke `data_source_tables`, dan memperbarui `status` menjadi `connected` atau `error` beserta alasan error yang mendasarinya.
- FR-8: Mengunggah file CSV atau Parquet (multipart upload hingga ukuran maksimum yang dikonfigurasi, default 200 MB) WAJIB melakukan streaming file ke `CALMA_DATA_DIR/uploads/`, menginferensi skema dan jumlah baris menggunakan Apache DataFusion, menyimpan dataset Parquet termaterialisasi di `CALMA_DATA_DIR/parquet/`, dan mendaftarkannya di `data_source_tables`. Satu konektor `local_file` WAJIB mendukung beberapa tabel hasil unggahan (melalui `connectorId` opsional saat upload; mengosongkan `connectorId` akan membuat konektor `local_file` baru bernama `name`).

### Query Plane SQL Read-Only yang Terjaga
- FR-9: User dengan role `admin` atau `editor` WAJIB dapat mengeksekusi query SQL ad-hoc read-only (`SELECT`, `WITH ... SELECT`, `EXPLAIN` biasa) terhadap konektor `postgres`, `clickhouse`, atau `local_file` (DataFusion) mana pun yang berstatus `connected` melalui `POST /api/v1/query/execute`. User dengan role `viewer` WAJIB menerima HTTP `403 Forbidden` pada `/api/v1/query/execute` dan hanya BOLEH memicu query buatan server yang terikat pada dashboard terpublikasi melalui `POST /api/v1/dashboards/:id/charts/:chartId/data`.
- FR-10: Query plane WAJIB menolak statement non-read-only (DDL/DML seperti `INSERT`, `UPDATE`, `DELETE`, `DROP`, `ALTER`, `TRUNCATE`, `CREATE`, `GRANT`, injeksi multi-statement `;`, serta `EXPLAIN ANALYZE` yang mengeksekusi mutasi di PostgreSQL) melalui parsing AST SQL (`sqlparser`). Tabel yang ditemukan memiliki default `is_queryable = true`, admin WAJIB dapat mengubah `is_queryable` melalui `PATCH /api/v1/connectors/:id/tables/:tableId`, dan query non-admin yang mereferensikan tabel dengan `is_queryable = false` WAJIB ditolak dengan `403`. Server WAJIB menegakkan batas `timeout_ms`, `max_rows`, dan `max_bytes` yang dapat dikonfigurasi.
- FR-10a: **Pertahanan berlapis (Defense in depth).** Pengecekan AST yang lolos bersifat perlu tetapi belum cukup. Penjaga WAJIB juga melakukan hal berikut:
  1. **Fail closed saat parsing.** Parse menggunakan dialect `sqlparser` milik konektor (`PostgreSqlDialect`, `ClickHouseDialect`, `GenericDialect` untuk DataFusion). Tolak setiap statement yang gagal di-parse dengan `QUERY_NOT_READ_ONLY`. Jangan pernah meneruskan SQL yang gagal di-parse oleh penjaga.
  2. **Blokir fungsi berefek samping.** Tolak fungsi dan table function yang ada di denylist per dialect. PostgreSQL: `pg_read_file`, `pg_read_binary_file`, `pg_ls_dir`, `lo_import`, `lo_export`, `dblink*`, `pg_terminate_backend`, `pg_cancel_backend`, `set_config`, `nextval`, `setval`. ClickHouse: `url`, `s3`, `s3Cluster`, `hdfs`, `file`, `remote`, `remoteSecure`, `mysql`, `postgresql`, `jdbc`, `odbc`, `executable`. DataFusion: tanpa DDL dan tanpa `CREATE EXTERNAL TABLE`. Hanya file Parquet terdaftar milik konektor tersebut yang boleh terlihat.
  3. **Tegakkan read-only di level database.** Query PostgreSQL dijalankan di dalam `BEGIN READ ONLY` dengan `statement_timeout`. Query ClickHouse dikirim dengan pengaturan `readonly=2` serta `max_execution_time` / `max_result_rows` / `max_result_bytes`. Operator disarankan memakai user database read-only (didokumentasikan, tidak dipaksakan).
  4. **Resolusi penuh referensi tabel.** Ini mencakup CTE, subquery, alias, dan nama ber-skema. Jika sebuah referensi tidak dapat diresolusi ke baris di `data_source_tables`, query WAJIB ditolak untuk non-admin (fail closed).
  5. **Jaga SQL hasil komposisi juga.** Penjaga yang sama WAJIB dijalankan pada setiap string SQL yang disusun Calma dari `sql` Dataset, `expression`/`filterSql` Metric, dan pengaturan chart. Pemeriksaan dijalankan saat aset di-commit dan sekali lagi sebelum setiap eksekusi chart data. Ekspresi Metric seperti `SUM(x)) ; DROP ...` ditolak saat waktu commit.

### Engine Sync Batch / Incremental Arrow Native (`PostgreSQL → ClickHouse`)
- FR-11: User dengan role `admin` atau `editor` WAJIB dapat mendefinisikan dan memicu pipeline sync nyata dari tabel sumber `postgres` ke tabel target `clickhouse` yang mendukung mode `full_snapshot` dan `incremental`. Pipeline WAJIB mensyaratkan `primaryKey` (satu atau lebih kolom kunci sumber non-null) dan `cursorColumn` (dengan `cursorType` eksplisit: `'timestamp' | 'int64' | 'text'`) saat `mode = 'incremental'`. Jika tabel target ClickHouse belum ada, Calma WAJIB membuatnya otomatis sebagai `ReplacingMergeTree(_calma_version, _calma_is_deleted)` yang diurutkan berdasarkan `primaryKey` (didukung sejak ClickHouse 23.2 dan diverifikasi terhadap image ClickHouse 24.8 LTS yang di-pin di `calma/ci/versions.toml`). Tabel memiliki dua kolom sistem:
  - `_calma_version UInt64`: **nomor urut run** monotonik milik pipeline (`sync_runs.run_seq`, dialokasikan di SQLite). Nilainya bukan nilai jam (wall-clock), sehingga clock skew atau dua run di milidetik yang sama tidak dapat mengacak urutan versi. Retry selalu mendapat `run_seq` lebih tinggi, sehingga barisnya menang saat deduplikasi.
  - `_calma_is_deleted UInt8 DEFAULT 0`: ditulis sebagai `0` pada Spec 01. Pemakaian engine dua argumen `ReplacingMergeTree(_calma_version, _calma_is_deleted)` sejak hari pertama memungkinkan CDC di Spec 05 mengirim marker penghapusan tanpa membuat ulang tabel target (engine ClickHouse tidak dapat diubah dengan `ALTER`).
  - **Keterbatasan yang diketahui:** mode `incremental` tidak dapat melihat hard delete di sumber. Baris yang dihapus di sumber tetap berada di target sampai run `full_snapshot` atau CDC Spec 05. UI dan dokumentasi API WAJIB menyatakan hal ini pada pipeline incremental.
  - **Konsumen wajib melakukan deduplikasi.** Pembaca tabel target kelolaan Calma akan melihat duplikat sampai ClickHouse menggabungkan (merge) parts. Editor Dataset WAJIB memberi peringatan ketika sebuah Dataset membaca target `ReplacingMergeTree` kelolaan Calma tanpa `FINAL` (atau pola `argMax` yang setara).
  - **Tipe kolom yang tidak didukung gagal sejak awal.** Array, range, `INTERVAL`, `BYTEA`, enum, dan domain kustom ditolak saat pembuatan pipeline dengan `VALIDATION_ERROR` yang mencantumkan nama kolom, kecuali kolom tersebut masuk ke daftar opsional `excludeColumns`. Kolom-kolom ini tidak pernah diam-diam dibuang atau diubah menjadi string saat runtime.
- FR-12: `POST /api/v1/sync-pipelines/:id/run` WAJIB memasukkan run ke antrean dengan `status = 'queued'` dan mengembalikan HTTP `202 Accepted` (mendukung `?wait=true` opsional dengan batas waktu untuk smoke run kecil). Pemicuan bersamaan pada pipeline yang sama saat ada run `queued` atau `running` WAJIB mengembalikan HTTP `409 Conflict`. Worker (background task `--role all` atau proses `--role worker`) WAJIB mengalirkan chunk `Apache Arrow RecordBatch` (default 10.000 baris), dan mematuhi aturan baca dan tulis berikut:
  - **Window incremental.** Baca baris dengan `cursor >= last_cursor_value - cursorLookback`, diurutkan berdasarkan `(cursorColumn, primaryKey)`. `ReplacingMergeTree(_calma_version, _calma_is_deleted)` melakukan deduplikasi secara idempoten atas batas yang berimpit dan retry dari run gagal. `cursorLookback` (default `5 menit` untuk `timestamp`, `0` untuk `int64`/`text`) membaca ulang baris terbaru. Tanpanya, baris yang di-commit terlambat oleh transaksi PostgreSQL panjang, yang `updated_at`-nya jatuh di bawah cursor tersimpan, akan terlewat selamanya.
  - **Batas atas.** Untuk cursor `timestamp`, window juga berhenti di `< now() - cursorSafetyLag` (default `0`, dapat dikonfigurasi).
  - **Cursor NULL.** Baris dengan cursor `NULL` tidak pernah dipilih oleh mode incremental. Jumlahnya WAJIB dilaporkan di `sync_runs.rows_skipped_null_cursor`.
  - **Full snapshot.** Baca di dalam satu transaksi PostgreSQL read-only `REPEATABLE READ` agar hasilnya konsisten. Tulis ke tabel staging per run `<targetTable>__calma_staging_<runSeq>`. Lalu tukar menggunakan `EXCHANGE TABLES` (atau `RENAME` saat pembuatan pertama) dan hapus tabel lama. `EXCHANGE TABLES` memerlukan database ClickHouse ber-engine `Atomic`, sehingga pengujian konektor WAJIB mendeteksi database target non-`Atomic` dan menolak pipeline `full_snapshot` di sana dengan `VALIDATION_ERROR`.
  - **Commit cursor.** Majukan `last_cursor_value` hanya setelah target mengonfirmasi penulisan, lalu catat metrik di `sync_runs`.
- FR-13: Pipeline sync WAJIB memetakan tipe inti PostgreSQL (`BOOL`, `INT2/4/8`, `FLOAT4/8`, `NUMERIC/DECIMAL`, `TEXT/VARCHAR`, `UUID`, `JSON/JSONB` sebagai string JSON, `DATE`, `TIMESTAMP/TIMESTAMPTZ` UTC) ke Arrow/ClickHouse dan menegakkan `schemaPolicy` (`auto_add_nullable` atau `pause_and_warn`). Pada `auto_add_nullable`, kolom nullable baru (atau `NOT NULL` dengan `DEFAULT`) BOLEH ditambahkan ke tabel ClickHouse; setiap kolom yang dihapus, perubahan family tipe yang tidak kompatibel, atau penyempitan presisi WAJIB menghentikan run dengan `status = 'paused_schema_drift'` dan detail drift terstruktur tanpa mengubah data target.
  - `NUMERIC(p,s)` dengan `p <= 76` dipetakan ke `Decimal(p,s)` di ClickHouse. `NUMERIC` tanpa batas presisi (unconstrained) dipetakan ke `String` secara default karena ClickHouse tidak memiliki decimal presisi sembarang; pemetaan ini WAJIB ditampilkan di pratinjau pipeline agar tidak terjadi diam-diam.
- FR-19: **Worker lease dan pemulihan crash.** Worker yang mengklaim run `queued` WAJIB mengisi `worker_id` dan `heartbeat_at`, lalu memperbarui `heartbeat_at` setidaknya setiap 10 detik selama berjalan. Run yang tertahan di `running` dengan `heartbeat_at` lebih lama dari `3 × interval heartbeat` WAJIB ditandai `failed` dengan `errorSummary: "WORKER_LOST"`. Pemeriksaan ini berjalan saat worker startup dan secara berkala, serta melepaskan pipeline agar dapat dijalankan ulang. Klaim WAJIB berupa `UPDATE ... WHERE status = 'queued'` bersyarat yang atomik, sehingga dua worker tidak pernah dapat mengklaim run yang sama. Tanpa aturan ini, satu proses yang crash akan meninggalkan pipeline dalam kondisi `409 SYNC_ALREADY_RUNNING` selamanya.

### Pembuatan Aset BI & Isolasi Draft/Published
- FR-14: User dengan role `admin` atau `editor` WAJIB dapat membuat, memperbarui, mempratinjau (`POST /api/v1/datasets/:id/preview`), dan menghapus **Datasets** virtual, **Metrics** (`expression` dalam dialect SQL konektor dasar, dikompilasi melalui adapter dialect tipis Calma untuk quoting identifier, `LIMIT`, `timeGrain`, dan filter terparameterisasi bertipe — tidak pernah interpolasi string mentah), **Charts** (bar, line, area, pie, scatter, table, KPI card yang dirender dengan ECharts), serta **Dashboards** (JSON grid layout kanonik, filter level dashboard, chart yang terpasang). Semua penulisan create/update/delete aset masuk melalui mutasi `POST /api/v1/commits`. Secara sengaja tidak ada route penulisan CRUD terpisah, sehingga tidak ada penulisan aset yang dapat melewati VCS.
- FR-15: **Publish yang dikunci per dashboard (Dashboard-pinned publishing).** Hanya `dashboards` yang menyimpan `published_commit_id` nullable. `POST /api/v1/dashboards/:id/publish` (`admin` atau `editor`) mengunci dashboard tersebut ke commit HEAD branch saat ini. Viewer meresolusi dashboard **dan setiap chart, metric, dan dataset yang direferensikannya** dari tree workspace milik commit yang dikunci tersebut. Akibatnya, mempublikasikan dashboard A tidak pernah mengubah apa yang dilihat viewer dashboard B, meskipun keduanya berbagi Metric yang sama. Desain `published_commit_id` per aset sebelumnya membocorkan perubahan aset bersama lintas dashboard. Viewer WAJIB hanya melihat dashboard dengan `published_commit_id` non-null di `GET /api/v1/dashboards`. Data chart untuk viewer diminta melalui dashboard (`POST /api/v1/dashboards/:id/charts/:chartId/data`), sehingga versi yang dikunci tidak pernah ambigu. Unpublish (`DELETE /api/v1/dashboards/:id/publish`) mengembalikan pointer tersebut ke `NULL`.

### Keamanan Perubahan Dua Lapis (Undo/Redo + Commit Workspace Immutable)
- FR-16: Editor Dashboard/Chart/Metric WAJIB mempertahankan stack perintah **Undo/Redo** di sisi klien (`Ctrl+Z` / `Ctrl+Y` atau `Ctrl+Shift+Z`) atas mutasi draft (memindah/mengubah ukuran widget, menambah/menghapus chart, edit filter, edit konfigurasi chart, edit rumus metric), menggabungkan (coalesce) event drag cepat, dan mendukung minimal 50 langkah undo per sesi pengeditan.
- FR-17: Menyimpan perubahan WAJIB membuat **Workspace Commit** immutable pada branch `main` yang mencakup aset `dataset`, `metric`, `chart`, dan `dashboard`. Konektor dikecualikan agar secret tidak pernah masuk ke riwayat VCS. Setiap commit mencatat `commit_id` (UUID), `parent_commit_id`, `author_user_id`, `message`, `created_at`, `content_hash`, dan entri `workspace_asset_changes` per aset (`create`, `update`, `delete`). Aturan penyimpanan dan konkurensi:
  - **Penyimpanan content-addressed.** Setiap versi aset disimpan satu kali di `asset_blobs`, dengan key SHA-256 dari JSON kanoniknya. Sebuah commit hanya menyimpan tree (`commit_tree_entries`: aset → hash blob). Aset yang tidak berubah berbagi blob antar commit, sehingga penyimpanan bertumbuh seiring *perubahan*, bukan *ukuran workspace × jumlah commit*. `content_hash` adalah SHA-256 dari entri tree yang diurutkan.
  - **JSON Kanonik** (urutan key RFC 8785 JCS, tanpa whitespace tidak signifikan). Array berisi objek yang dapat diidentifikasi WAJIB di-key dengan ID stabil: `layout` berdasarkan `chartId`, `filters` berdasarkan `id`. Path diff dan blame menjadi stabil (`/layout/<chartId>/w`, bukan `/layout/3/w`), dan pengurutan ulang widget tidak mengatribusikan ulang setiap field.
  - **HEAD Branch.** HEAD branch disimpan di `workspace_branches`. Sebuah commit hanya diterima jika, untuk setiap aset yang dimutasi, `baseBlobHash` (versi tempat editor mulai mengedit) masih sama dengan blob aset tersebut di HEAD. Commit yang menyentuh aset berbeda (disjoint) melakukan fast-forward meskipun `parentCommitId` sudah tertinggal. Hanya tumpang tindih nyata yang mengembalikan `409 HEAD_MOVED`, beserta ID aset yang konflik.
  - **Penghapusan mempertahankan riwayat.** Penghapusan menghilangkan aset dari tree baru, tetapi blob-nya tetap disimpan. Dashboard yang dikunci ke commit lama tetap dapat merendernya sampai dipublikasikan ulang.
- FR-18: User dengan role `admin` atau `editor` WAJIB dapat memeriksa riwayat commit, menghitung **structural JSON diff** antara dua commit mana pun, melihat metadata **blame** (commit terakhir, author, timestamp, message) untuk field dashboard/chart/metric/dataset mana pun, dan melakukan **rollback** baik seluruh workspace maupun `assetTargets[]` tertentu ke commit sebelumnya dengan menambahkan commit **baru** (tidak pernah menghapus atau mengubah riwayat). Viewer WAJIB menerima `403` pada endpoint riwayat commit, diff, blame, dan workspace draft.

---

## Kebutuhan Non-Fungsional (Non-Functional Requirements)

- NFR-1: **Keamanan & Zero Secret Leakage:** Hash password WAJIB menggunakan `argon2id` (memory ≥ 19 MiB, iterations ≥ 2, parallelism ≥ 1). Secret hasil dekripsi TIDAK BOLEH muncul di respons HTTP, log terstruktur, string error, `audit_events`, atau snapshot commit (disamarkan menjadi `"[REDACTED]"`).
- NFR-2: **Latensi API:** Endpoint CRUD control-plane (daftar `GET`, riwayat commit, diff, blame) WAJIB merespons dalam `< 200 ms` p95 untuk workspace hingga 500 aset dan 2.000 commit pada SQLite WAL lokal.
- NFR-3: **Batas Memori Sync:** Sync batch/incremental untuk tabel PostgreSQL berisi 1.000.000 baris ke ClickHouse WAJIB mengalir dalam batch Arrow terbatas tanpa melebihi `512 MiB` resident memory (RSS) di atas baseline.
- NFR-4: **Batas Keamanan Query:** `POST /api/v1/query/execute`, `POST /api/v1/charts/:id/data` (pratinjau editor atas HEAD), dan `POST /api/v1/dashboards/:id/charts/:chartId/data` WAJIB menegakkan batas atas server yang keras: `timeout_ms <= 60000`, `max_rows <= 50000`, `max_bytes <= 20971520` (20 MiB).
- NFR-5: **Kemandirian Binary:** `cargo build --release` (setelah build statis `web/`) WAJIB menghasilkan satu executable `calma` mandiri yang berjalan bersih di Linux tanpa Node.js, npm, Prisma, Java, header dev OpenSSL, atau Docker.
- NFR-6: **Observabilitas:** Server WAJIB menyediakan `GET /api/v1/health` (liveness + ping SQLite) dan memancarkan log JSON terstruktur (`tracing`) yang memuat `request_id`, `user_id`, metode/path HTTP, status, dan durasi dalam milidetik.
- NFR-7: **Lisensi & Kebersihan Dependensi:** Workspace WAJIB mendeklarasikan `Apache-2.0` di `Cargo.toml` dan `LICENSE`, dan `cargo audit` WAJIB melaporkan nol advisory Critical/High yang belum dimitigasi sebelum sign-off rilis.
- NFR-8: **Aksesibilitas & UX Global:** UI SPA WAJIB ditulis dalam bahasa Inggris, mendukung navigasi keyboard untuk aksi inti editor (`Ctrl+Z`/`Ctrl+Y`/`Ctrl+S`), dan tampil bersih pada viewport `>= 1280x720`.
- NFR-9: **Test Harness Zero-Simulation:** Setiap AC yang menyentuh PostgreSQL atau ClickHouse WAJIB berjalan di CI melawan container server nyata (`testcontainers-rs`; Docker hanya merupakan dependensi *saat pengujian dan dev lokal* serta tidak bertentangan dengan NFR-5). Versi image WAJIB di-pin di `calma/ci/versions.toml` ke **PostgreSQL 16** (`postgres:16-alpine`) dan **ClickHouse 24.8 LTS** (`clickhouse/clickhouse-server:24.8`), serta dicerminkan dalam file khusus dev `calma/docker-compose.dev.yml` untuk inspeksi lokal di DBeaver. Klien database mock dilarang dalam pengujian AC. Pengujian unit murni (SQL guard, JSON kanonik, diff) boleh menggunakan fixture.
- NFR-10: **Verifikasi NFR yang Terukur:** NFR-2 diverifikasi dengan benchmark ber-seed (`calma bench seed --assets 500 --commits 2000` diikuti pengukuran latensi p95). NFR-3 diverifikasi dengan mengambil sampel `VmRSS` di `/proc/self/status` selama sync 1.000.000 baris. Kedua hasil WAJIB dicatat lengkap dengan tanggal dan commit SHA pada sign-off M3/M4.
- NFR-11: **SDLC, CI/CD & Kesiapan Operasional:** Pipeline CI otomatis (`.github/workflows/ci.yml`) WAJIB menjadi gate pada setiap pull request dan sign-off milestone untuk `spec_validator.py --strict` (skor ≥ 80), typecheck TypeScript dan build statis `web/`, `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, pengujian unit serta AC/EC terhadap container nyata (`NFR-9`), dan `cargo audit` (`NFR-7`). Untuk operasional harian store metadata dan log SQLite WAL (`calma.db`), CLI WAJIB menyediakan `calma backup --output <path>` yang menjalankan online backup konsisten (`VACUUM INTO`) tanpa memblokir pembaca, dan `calma serve` WAJIB menangani `SIGTERM`/`SIGINT` dengan pengurasan (draining) request HTTP secara graceful (timeout default 10 detik), pelepasan lease worker, serta penutupan SQLite WAL yang bersih.

---

## Kriteria Penerimaan (Acceptance Criteria)

### AC-1: Startup Single-Binary, SPA Tertanam, Backup & Graceful Shutdown (FR-1, FR-2, NFR-11)
- **Given** lingkungan Linux baru tanpa proses Node.js yang berjalan serta `CALMA_MASTER_KEY` dan `CALMA_CONNECTOR_HOST_ALLOWLIST` yang valid
- **When** operator menjalankan `calma serve --role all --port 8080`
- **Then** migrasi SQLite WAL selesai otomatis, `GET /api/v1/health` mengembalikan HTTP `200` dengan `{"status":"ok","db":"ok"}`, dan `GET /` menyajikan HTML SPA React tertanam (`Content-Type: text/html`).
- **When** operator menjalankan `calma backup --output /tmp/calma-backup.db` saat `calma serve` sedang online lalu mengirim `SIGTERM` ke `calma serve`
- **Then** `/tmp/calma-backup.db` lulus `PRAGMA integrity_check` SQLite dengan `"ok"`, dan `calma serve` menyelesaikan drain lalu keluar dengan kode `0` dalam 10 detik.

### AC-2: Konfigurasi Production Fail-Closed & Enkripsi Secret (FR-3, FR-6)
- **Given** `CALMA_ENV=production` dan salah satu dari `CALMA_MASTER_KEY` tidak diset/bukan 32 byte atau `CALMA_CONNECTOR_HOST_ALLOWLIST` tidak diset/kosong
- **When** `calma serve` dijalankan
- **Then** proses keluar dengan kode non-zero beserta pesan error konfigurasi yang jelas dan tidak melakukan bind ke port HTTP.
- **Given** `CALMA_MASTER_KEY` yang valid dan seorang `admin` terautentikasi membuat konektor `postgres` dengan password `"s3cr3t-pg-pass"`
- **When** tabel SQLite `connectors` dan respons HTTP dari `GET /api/v1/connectors` diperiksa
- **Then** database menyimpan ciphertext dengan nonce acak (plaintext `"s3cr3t-pg-pass"` tidak ada) dan respons API menghilangkan field password (`hasPassword: true`).

### AC-3: Bootstrap Admin First-Run Tanpa Password Hardcode (FR-4, FR-5)
- **Given** tabel `users` kosong
- **When** pemanggil tanpa autentikasi mengakses `GET /api/v1/connectors` atau mencoba login dengan kredensial lama `admin@lentera.io` / `admin123`
- **Then** server merespons dengan HTTP `401`.
- **When** operator membuat admin melalui `calma bootstrap-admin --email ops@example.com --password <strong-password>` dan login via `POST /api/v1/auth/login`
- **Then** password disimpan sebagai hash `argon2id`, cookie sesi `HttpOnly` diterbitkan, dan request berikutnya ke `GET /api/v1/auth/me` mengembalikan role `"admin"`.

### AC-4: Penegakan RBAC untuk Role Viewer (FR-4, FR-6, FR-9, FR-15, FR-18)
- **Given** user terautentikasi dengan role `"viewer"`
- **When** mereka memanggil `GET /api/v1/dashboards` atau `POST /api/v1/dashboards/:id/charts/:chartId/data` untuk dashboard terpublikasi
- **Then** server mengembalikan HTTP `200`, dan daftar dashboard hanya berisi dashboard dengan `published_commit_id` non-null.
- **When** mereka memanggil `POST /api/v1/query/execute`, `POST /api/v1/connectors`, `POST /api/v1/sync-pipelines`, `GET /api/v1/commits`, atau `POST /api/v1/commits`
- **Then** server mengembalikan HTTP `403 Forbidden`.

### AC-5: Pengujian Konektor PostgreSQL dan ClickHouse Nyata & Audit (FR-6, FR-7)
- **Given** instance PostgreSQL yang terjangkau dengan tabel `public.orders` dan instance ClickHouse HTTP(S) yang terjangkau dengan tabel `analytics.events`
- **When** seorang `editor` memanggil `POST /api/v1/connectors/{id}/test`
- **Then** skema, nama tabel, dan tipe kolom nyata disimpan di `data_source_tables` dengan `is_queryable = true`, `status: "connected"` dikembalikan, dan pembuatan/pembaruan konektor dicatat di `audit_events`.
- **When** seorang `editor` menguji konektor yang mengarah ke host tidak terjangkau atau password tidak valid
- **Then** server mengembalikan HTTP `200` dengan `success: false`, menyimpan `status: "error"`, menyertakan pesan error koneksi/auth nyata, dan mengembalikan nol tabel mock/demo.

### AC-6: Ingesti Streaming CSV/Parquet Multi-Tabel via DataFusion (FR-8)
- **Given** seorang `editor` mengunggah file CSV berisi 10.000 baris melalui `POST /api/v1/connectors/upload` yang membuat konektor `local_file`, lalu mengunggah CSV kedua dengan menyertakan `connectorId` tersebut
- **When** kedua ingesti selesai
- **Then** kedua file Parquet ada di `CALMA_DATA_DIR/parquet/`, kedua tabel terdaftar di bawah konektor `local_file` yang sama di `data_source_tables` dengan tipe Arrow hasil inferensi, dan tabel pertama melaporkan `rowCount: 10000`.

### AC-7: Eksekusi Query SQL Read-Only Terjaga & Toggle Tabel (FR-9, FR-10)
- **Given** konektor `postgres`, `clickhouse`, atau `local_file` berstatus `connected`
- **When** seorang `editor` mengirim `SELECT count(*) AS cnt FROM orders` via `POST /api/v1/query/execute`
- **Then** server mengembalikan HTTP `200` dengan `columns`, `rows`, `rowCount`, dan `elapsedMs`.
- **When** seorang `editor` mengirim `DROP TABLE orders`, `SELECT 1; DELETE FROM orders`, atau `EXPLAIN ANALYZE DELETE FROM orders`
- **Then** server menolak request dengan HTTP `400` dan `code: "QUERY_NOT_READ_ONLY"` tanpa meneruskan SQL tersebut.
- **When** seorang `admin` menyetel `is_queryable = false` pada `orders` dan seorang `editor` melakukan query ke `orders`
- **Then** server mengembalikan HTTP `403 Forbidden`.

### AC-8: Sync Arrow Asinkron Idempoten PostgreSQL → ClickHouse (FR-11, FR-12)
- **Given** tabel PostgreSQL `orders` dengan 25.000 baris (PK `id`, cursor monotonik `updated_at`) dan pipeline sync yang menargetkan tabel ClickHouse `raw_orders` yang belum ada
- **When** seorang `editor` memanggil `POST /api/v1/sync-pipelines/{id}/run`
- **Then** server merespons HTTP `202 Accepted` dengan `status: "queued"`, otomatis membuat `raw_orders` dengan `ReplacingMergeTree(_calma_version, _calma_is_deleted) ORDER BY (id)`, mengalirkan seluruh 25.000 baris dalam batch Arrow, selesai dengan `status: "success"`, `rowsRead: 25000`, `rowsWritten: 25000`, dan memajukan `lastCursorValue` ke `updated_at` maksimum.
- **When** 500 baris baru dimasukkan (termasuk baris yang berbagi nilai batas `updated_at`) dan pipeline dijalankan kembali
- **Then** jumlah baris `FINAL` di `raw_orders` tepat `25500` tanpa duplikat.
- **When** run `full_snapshot` dijalankan terhadap `raw_orders`
- **Then** data ditulis ke tabel staging dan ditukar secara atomik melalui `EXCHANGE TABLES`.

### AC-9: Proteksi Schema Drift pada Sync (FR-13)
- **Given** pipeline sync yang dikonfigurasi dengan `schemaPolicy: "pause_and_warn"`
- **When** sebuah kolom sumber di PostgreSQL berubah tipe secara tidak kompatibel (`INTEGER` → `TEXT`) atau dihapus sebelum run berikutnya
- **Then** run sync berhenti dengan `status: "paused_schema_drift"`, mempertahankan data target yang ada serta `lastCursorValue` tetap utuh, dan menampilkan detail drift kolom yang tepat di `errorSummary`.

### AC-10: Isolasi Dataset, Metric, Chart & Dashboard Terpublikasi (FR-14, FR-15)
- **Given** seorang `editor` membuat Dataset virtual, Metric (`SUM(amount)`), Chart bar ECharts, memasangnya ke Dashboard `Sales`, melakukan commit `C1`, dan memanggil `POST /api/v1/dashboards/{id}/publish`
- **When** seorang `viewer` membuka Dashboard `Sales`
- **Then** chart merender data agregasi nyata dari commit `C1`.
- **When** `editor` menyimpan commit draft `C2` yang mengubah nama `Sales` menjadi `"Sales WIP"` tanpa memanggil publish
- **Then** `viewer` tetap melihat `"Sales"` dari `C1` sementara `editor` melihat `"Sales WIP"` dari `C2`.

### AC-11: Stack Undo/Redo Draft di Editor (FR-16)
- **Given** seorang `editor` membuka draft Dashboard berisi 2 chart
- **When** mereka memindah Chart A, mengubah ukuran Chart B, menghapus Chart B, lalu menekan `Ctrl+Z` dua kali
- **Then** Chart B dipulihkan ke geometri sebelum resize; menekan `Ctrl+Y` sekali menerapkan ulang resize tanpa memicu commit server hingga tombol Save/Commit diklik.

### AC-12: Commit Immutable, Structural Diff, Blame & Rollback Parsial (FR-17, FR-18)
- **Given** commit `C1` yang dibuat oleh Alice berisi Dashboard `Sales` (`"Sales v1"`) dan Metric `GMV` (`SUM(price)`)
- **When** Bob mengedit judul Dashboard menjadi `"Sales v2"` dan Metric `GMV` menjadi `SUM(net_price)` lalu menyimpan commit `C2` dengan pesan `"Switch GMV to net price"`
- **Then** `GET /api/v1/commits/diff?from=C1&to=C2` mengembalikan diff JSON pointer yang tepat untuk kedua aset (elemen array dialamatkan dengan ID stabil, misalnya `/layout/<chartId>/w`); `GET /api/v1/blame?assetType=metric&assetId=<id>` mengatribusikan `expression` ke Bob pada `C2`; dan `POST /api/v1/commits/C1/rollback` dengan `{"assetTargets":[{"assetType":"metric","assetId":"<gmvId>"}]}` membuat commit **baru** `C3` yang memulihkan `SUM(price)` sementara Dashboard `Sales` tetap di `"Sales v2"` serta menjaga `C1` dan `C2` tetap immutable.

### AC-13: Pertahanan Berlapis Query Plane (FR-10a)
- **Given** konektor `clickhouse` dan konektor `postgres` yang berstatus `connected`
- **When** seorang `editor` mengirim `SELECT * FROM url('http://169.254.169.254/latest/meta-data', 'TSV', 'x String')` ke ClickHouse, atau `SELECT pg_read_file('/etc/passwd')` ke PostgreSQL
- **Then** server mengembalikan HTTP `400` dengan `code: "QUERY_NOT_READ_ONLY"` dan tidak meneruskan apa pun.
- **When** seorang `editor` mengirim SQL yang tidak dapat di-parse oleh dialect konektor
- **Then** server mengembalikan HTTP `400` (`QUERY_NOT_READ_ONLY`), melakukan fail closed.
- **When** seorang `editor` melakukan commit Metric dengan `expression: "SUM(x)) ; DROP TABLE orders --"`
- **Then** `POST /api/v1/commits` mengembalikan HTTP `400` (`QUERY_NOT_READ_ONLY`) dan tidak ada commit yang dibuat.

### AC-14: Lookback Commit Terlambat & Pemulihan Crash Worker (FR-12, FR-19)
- **Given** pipeline incremental `timestamp` dengan `cursorLookback = 5 minutes` yang run terakhirnya memajukan cursor ke `T`
- **When** transaksi PostgreSQL panjang melakukan commit baris dengan `updated_at = T - 2 minutes` setelah run tersebut, lalu pipeline dijalankan kembali
- **Then** baris tersebut hadir di target, dan jumlah `FINAL` tidak menunjukkan duplikat dari baris yang sebelumnya telah di-sync.
- **Given** sebuah proses worker dimatikan paksa (`SIGKILL`) saat run berstatus `running`
- **When** worker restart dan timeout heartbeat terlampaui
- **Then** run ditandai `failed` dengan `errorSummary: "WORKER_LOST"`, `lastCursorValue` tidak berubah, dan `POST /api/v1/sync-pipelines/{id}/run` mengembalikan `202` alih-alih `409`.

### AC-15: Publish Dikunci per Dashboard & Commit Konkuren Disjoint (FR-15, FR-17)
- **Given** Dashboard `Sales` dan `Ops` sama-sama mereferensikan Metric `GMV` (`SUM(price)`), dan keduanya dipublikasikan pada commit `C1`
- **When** seorang `editor` mengubah `GMV` menjadi `SUM(net_price)` di commit `C2` dan hanya mempublikasikan `Sales`
- **Then** viewer `Sales` mendapatkan data yang dihitung dengan `SUM(net_price)`, sementara viewer `Ops` tetap mendapatkan `SUM(price)` dari `C1`.
- **Given** Alice dan Bob sama-sama mulai mengedit dari HEAD `C2`, Alice mengedit Chart `A` dan Bob mengedit Chart `B`
- **When** Alice melakukan commit `C3`, lalu Bob melakukan commit dengan `parentCommitId: C2`
- **Then** commit Bob diterima sebagai `C4` (parent `C3`) karena asetnya disjoint. Jika Bob juga mengedit Chart `A`, ia akan menerima `409 HEAD_MOVED` yang mencantumkan ID Chart `A`.

---

## Kasus Tepi (Edge Cases)

- EC-1: **Penulisan target gagal di tengah sync:** Ketika ClickHouse terputus setelah batch 2 dari 5, run WAJIB menandai `status: "failed"`, membiarkan `lastCursorValue` tidak berubah, dan mengandalkan `ReplacingMergeTree(_calma_version, _calma_is_deleted)` agar retry berikutnya menduplikasi ulang batch 1–2 secara bersih tanpa perhitungan ganda.
- EC-2: **`CALMA_MASTER_KEY` tidak valid atau dirotasi:** Upaya mendekripsi secret konektor tersimpan menggunakan key yang tidak cocok WAJIB mengembalikan HTTP `500` dengan `SECRET_DECRYPTION_FAILED` tanpa mencatat ciphertext/materi key ke log atau membuat server crash.
- EC-3: **Commit konkuren pada `main`:** SQLite menyerialisasi penulisan commit (`BEGIN IMMEDIATE`). Jika mutasi dua editor menyentuh aset yang sama dan `baseBlobHash` pemanggil kedua tidak lagi cocok dengan HEAD, pemanggil kedua WAJIB menerima HTTP `409 Conflict` dengan `code: "HEAD_MOVED"`, `headCommitId` saat ini, dan daftar ID aset yang konflik. Edit yang disjoint tetap fast-forward (FR-17).
- EC-4: **Upload CSV terlalu besar atau rusak:** Melebihi `maxUploadBytes` WAJIB membatalkan streaming dengan HTTP `413` dan menghapus file sementara parsial; UTF-8 yang rusak atau sintaks CSV yang tidak valid WAJIB mengembalikan HTTP `400` dengan detail error parsing per baris.
- EC-5: **Query SQL lambat atau tak terkendali:** Melebihi `timeout_ms` atau `max_bytes` WAJIB membatalkan stream eksekusi yang mendasarinya, melepaskan resource koneksi, dan mengembalikan HTTP `408` (`QUERY_TIMEOUT`) atau `413` (`BYTE_LIMIT_EXCEEDED`).
- EC-6: **Tabel sumber kosong saat sync:** Melakukan sync pada tabel PostgreSQL berisi 0 baris WAJIB berhasil dengan `rowsRead: 0`, `rowsWritten: 0`, tanpa mereset `lastCursorValue`.
- EC-7: **Penghapusan aset atau rollback parsial yang memutus referensi:** Menghapus Dataset yang direferensikan oleh Chart/Metric aktif, atau melakukan rollback aset ke snapshot yang menghapus kolom/aset anak yang direferensikan, WAJIB mengembalikan HTTP `409 Conflict` yang mencantumkan ID dependen pemblokir kecuali digabung secara atomik dalam commit yang sama.
- EC-8: **Kontensi busy lock SQLite:** Koneksi SQLite `sqlx` WAJIB mengonfigurasi `journal_mode=WAL`, `foreign_keys=ON`, dan `busy_timeout=5000`.
- EC-9: **Proteksi cross-origin / CSRF:** Endpoint mutasi yang diautentikasi dengan cookie WAJIB menolak request yang header `Origin`-nya (atau `Referer` saat `Origin` tidak ada) tidak cocok dengan origin server sendiri atau entri di `CALMA_ALLOWED_ORIGINS`. Pemeriksaan aktif secara default; request tanpa kedua header tersebut ditolak.
- EC-10: **Pemicuan sync konkuren:** Memanggil `POST /api/v1/sync-pipelines/:id/run` saat run lain untuk pipeline yang sama berstatus `queued` atau `running` WAJIB mengembalikan HTTP `409 Conflict` (`SYNC_ALREADY_RUNNING`).
- EC-11: **Hard delete sumber pada mode incremental:** Baris yang dihapus di PostgreSQL tetap berada di target ClickHouse. Ini merupakan keterbatasan yang didokumentasikan (FR-11), bukan bug. API detail pipeline WAJIB mengembalikan `deletesPropagated: false` untuk pipeline `incremental`.
- EC-12: **Brute force login:** Kegagalan login ke-6 untuk email atau IP yang sama dalam 15 menit WAJIB mengembalikan HTTP `429` (`RATE_LIMITED`) dengan header `Retry-After`, meskipun password benar.
- EC-13: **Host konektor di luar allowlist:** Dengan `CALMA_CONNECTOR_HOST_ALLOWLIST=10.20.0.0/16`, konektor yang mengarah ke hostname yang teresolusi ke `127.0.0.1` WAJIB ditolak dengan `400` (`VALIDATION_ERROR`) sebelum socket apa pun dibuka.
- EC-14: **Database ClickHouse non-Atomic:** Membuat pipeline `full_snapshot` ke database yang engine-nya bukan `Atomic` WAJIB gagal dengan `400` (`VALIDATION_ERROR`) yang menjelaskan bahwa `EXCHANGE TABLES` tidak tersedia.

---

## Kontrak API (API Contracts)

Semua route menggunakan awalan `/api/v1`. Respons error mengikuti satu amplop tunggal:

```typescript
interface ApiError {
  error: {
    code:
      | 'UNAUTHORIZED'
      | 'FORBIDDEN'
      | 'NOT_FOUND'
      | 'CONFLICT'
      | 'HEAD_MOVED'
      | 'SYNC_ALREADY_RUNNING'
      | 'VALIDATION_ERROR'
      | 'QUERY_NOT_READ_ONLY'
      | 'QUERY_TIMEOUT'
      | 'BYTE_LIMIT_EXCEEDED'
      | 'SECRET_DECRYPTION_FAILED'
      | 'SCHEMA_DRIFT'
      | 'RATE_LIMITED'
      | 'UPSTREAM_ERROR'
      | 'NOT_IMPLEMENTED'
      | 'METHOD_NOT_ALLOWED'
      | 'INTERNAL_ERROR';
    message: string;
    details?: Record<string, unknown>;
  };
}
```

### Auth & Health
- `GET /api/v1/health` → `{ status: 'ok'; db: 'ok' | 'error'; version: string }`
- `POST /api/v1/auth/bootstrap` → membuat `admin` pertama saat `users` kosong (memerlukan `bootstrapToken`)
- `POST /api/v1/auth/login` → menyetel cookie sesi `HttpOnly`
- `POST /api/v1/auth/logout` → mencabut sesi & menghapus cookie
- `GET /api/v1/auth/me` → profil user saat ini
- `POST /api/v1/users` (khusus `admin`) → membuat user dengan role
- `GET /api/v1/users` (khusus `admin`) → melihat daftar user
- `PATCH /api/v1/users/:id` (khusus `admin`) → `{ role?: UserRole; disabled?: boolean }` (menonaktifkan akan mencabut sesi)

```typescript
type UserRole = 'admin' | 'editor' | 'viewer';

interface UserDto {
  id: string;
  email: string;
  name: string;
  role: UserRole;
  disabled: boolean;
  createdAt: string;
}

interface LoginRequest {
  email: string;
  password: string;
}
```

### Konektor, Allowlist Tabel & Upload
- `GET /api/v1/connectors`
- `POST /api/v1/connectors`
- `PATCH /api/v1/connectors/:id`
- `DELETE /api/v1/connectors/:id`
- `POST /api/v1/connectors/:id/test`
- `PATCH /api/v1/connectors/:id/tables/:tableId` (khusus `admin`) → `{ isQueryable: boolean }`
- `POST /api/v1/connectors/upload` (`multipart/form-data`: `file`, `name`, `tableName`, `connectorId` opsional)

```typescript
type ConnectorType = 'postgres' | 'clickhouse' | 'local_file';

interface CreateConnectorRequest {
  name: string;
  type: ConnectorType;
  host?: string;
  port?: number;
  database?: string;
  schema?: string;
  username?: string;
  password?: string;
  tls?: boolean;
}

interface ConnectorDto {
  id: string;
  name: string;
  type: ConnectorType;
  host: string | null;
  port: number | null;
  database: string | null;
  schema: string | null;
  username: string | null;
  hasPassword: boolean;
  tls: boolean;
  status: 'connected' | 'disconnected' | 'error';
  lastError: string | null;
  lastTestedAt: string | null;
  tables: DiscoveredTableDto[];
}

interface DiscoveredTableDto {
  id: string;
  schemaName: string;
  name: string;
  tableType: 'table' | 'view' | 'materialized_view' | 'parquet';
  isQueryable: boolean;
  rowCount: number | null;
  columns: { name: string; dataType: string; nullable: boolean; isPrimaryKey: boolean }[];
}
```

### Query Plane
- `POST /api/v1/query/execute` (khusus `admin` | `editor`)

```typescript
interface QueryExecuteRequest {
  connectorId: string;
  sql: string;
  timeoutMs?: number; // batas maks 60000
  maxRows?: number;   // batas maks 50000
  maxBytes?: number;  // batas maks 20971520
}

interface QueryExecuteResponse {
  columns: { name: string; arrowType: string }[];
  rows: unknown[][];
  rowCount: number;
  truncated: boolean;
  elapsedMs: number;
}
```

### Sync Pipelines (`PostgreSQL → ClickHouse`)
- `GET /api/v1/sync-pipelines`
- `POST /api/v1/sync-pipelines`
- `GET /api/v1/sync-pipelines/:id` → mencakup `deletesPropagated: boolean`
- `PATCH /api/v1/sync-pipelines/:id` / `DELETE /api/v1/sync-pipelines/:id` (`409` selama ada run `queued`/`running`)
- `POST /api/v1/sync-pipelines/:id/run` (`?wait=true` opsional; default HTTP `202 Accepted`)
- `GET /api/v1/sync-pipelines/:id/runs`

```typescript
type SyncMode = 'full_snapshot' | 'incremental';
type CursorType = 'timestamp' | 'int64' | 'text';
type SchemaEvolutionPolicy = 'auto_add_nullable' | 'pause_and_warn';

interface CreateSyncPipelineRequest {
  name: string;
  sourceConnectorId: string;
  sourceSchema: string;
  sourceTable: string;
  targetConnectorId: string;
  targetDatabase: string;
  targetTable: string;
  primaryKey: string[];
  mode: SyncMode;
  cursorColumn?: string;
  cursorType?: CursorType;
  schemaPolicy: SchemaEvolutionPolicy;
  batchSize?: number;              // default 10000
  cursorLookbackSeconds?: number;  // default 300 untuk cursor timestamp, 0 untuk lainnya
  cursorSafetyLagSeconds?: number; // default 0
  excludeColumns?: string[];       // opt-out eksplisit untuk tipe yang tidak didukung
}

interface SyncRunDto {
  id: string;
  pipelineId: string;
  status: 'queued' | 'running' | 'success' | 'failed' | 'paused_schema_drift';
  rowsRead: number;
  rowsWritten: number;
  bytesWritten: number;
  rowsSkippedNullCursor: number;
  runSeq: number;
  cursorBefore: string | null;
  cursorAfter: string | null;
  errorSummary: string | null;
  startedAt: string | null;
  finishedAt: string | null;
  createdAt: string;
}
```

### Definisi Aset BI & Endpoint Query
- `GET /api/v1/workspace` (viewer hanya menerima snapshot `published`; editor/admin menerima `HEAD`)
- `GET /api/v1/dashboards`
- `POST /api/v1/dashboards/:id/publish` (`admin` | `editor`) → mengunci dashboard ke HEAD branch saat ini
- `DELETE /api/v1/dashboards/:id/publish` (`admin` | `editor`) → unpublish
- `POST /api/v1/datasets/:id/preview` (`admin` | `editor`)
- `POST /api/v1/charts/:id/data` (`admin` | `editor`; merender HEAD untuk pratinjau authoring)
- `POST /api/v1/dashboards/:id/charts/:chartId/data` (`viewer` diizinkan; meresolusi chart, metric, dan dataset dari tree `published_commit_id` dashboard; nilai filter bertipe dikompilasi per dialect)

```typescript
type TimeGrain = 'hour' | 'day' | 'week' | 'month' | 'quarter' | 'year';
type ChartType = 'bar' | 'line' | 'area' | 'pie' | 'scatter' | 'table' | 'kpi';

interface DatasetDef {
  name: string;
  description?: string;
  connectorId: string;
  sql: string;
}

interface MetricDef {
  name: string;
  description?: string;
  datasetId: string;
  expression: string; // dialect SQL konektor, mis. SUM(amount)
  defaultTimeGrain?: TimeGrain;
  filterSql?: string;
}

interface ChartDef {
  name: string;
  description?: string;
  datasetId: string;
  chartType: ChartType;
  metricIds: string[];
  dimensionColumns: string[];
  timeColumn?: string;
  timeGrain?: TimeGrain;
  limit?: number;
  sort?: { column: string; direction: 'asc' | 'desc' }[];
  echartsOptions?: Record<string, unknown>;
}

interface DashboardDef {
  title: string;
  description?: string;
  layout: { chartId: string; x: number; y: number; w: number; h: number }[];
  filters: { id: string; column: string; operator: 'eq' | 'in' | 'gte' | 'lte' | 'between'; defaultValue?: unknown }[];
}

interface RuntimeFilter {
  filterId: string;
  value: string | number | boolean | (string | number)[] | null;
}

interface ChartDataRequest {
  filters?: RuntimeFilter[];
  maxRows?: number;
}
```

### VCS Workspace (Commit, Diff, Blame, Rollback)
- `GET /api/v1/commits?limit=50&cursor=<id>` (`admin` | `editor`)
- `POST /api/v1/commits` (`admin` | `editor`)
- `GET /api/v1/commits/diff?from=<commitId>&to=<commitId>` (`admin` | `editor`)
- `GET /api/v1/blame?assetType=<type>&assetId=<id>` (`admin` | `editor`)
- `POST /api/v1/commits/:id/rollback` (`admin` | `editor`)

```typescript
type AssetType = 'dataset' | 'metric' | 'chart' | 'dashboard';

interface AssetMutation {
  assetType: AssetType;
  assetId: string;
  action: 'create' | 'update' | 'delete';
  baseBlobHash: string | null; // blob tempat editor mulai mengedit; null untuk create
  payload: DatasetDef | MetricDef | ChartDef | DashboardDef | null;
}

interface CreateCommitRequest {
  parentCommitId: string | null;
  message: string;
  mutations: AssetMutation[];
}

interface RollbackRequest {
  message?: string;
  assetTargets?: { assetType: AssetType; assetId: string }[]; // kosong = rollback seluruh workspace
}

interface CommitDto {
  id: string;
  branch: string;
  parentCommitId: string | null;
  authorId: string;
  authorEmail: string;
  message: string;
  contentHash: string;
  changedAssets: { assetType: AssetType; assetId: string; action: 'create' | 'update' | 'delete' }[];
  createdAt: string;
}

interface StructuralDiffResponse {
  fromCommitId: string;
  toCommitId: string;
  entries: {
    assetType: AssetType;
    assetId: string;
    changeKind: 'added' | 'removed' | 'modified';
    fieldDiffs: { path: string; before: unknown; after: unknown }[];
  }[];
}

interface BlameResponse {
  assetType: AssetType;
  assetId: string;
  fields: {
    path: string;
    commitId: string;
    authorEmail: string;
    message: string;
    updatedAt: string;
  }[];
}
```

---

## Model Data (Data Models)

### `users`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| email | TEXT | NOT NULL, UNIQUE |
| name | TEXT | NOT NULL |
| password_hash | TEXT | NOT NULL (string PHC `argon2id`) |
| role | TEXT | NOT NULL, CHECK (`role IN ('admin','editor','viewer')`) |
| disabled | INTEGER | NOT NULL DEFAULT 0 |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |
| updated_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `sessions`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (SHA-256 dari token opaque) |
| user_id | TEXT | NOT NULL, REFERENCES `users(id)` ON DELETE CASCADE |
| expires_at | TEXT | NOT NULL (RFC 3339 UTC) |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `audit_events`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| actor_id | TEXT | NULL, REFERENCES `users(id)` |
| action | TEXT | NOT NULL (`connector.create`, `connector.test`, `table.toggle_queryable`, `dashboard.publish`, `auth.login`, dll.) |
| target_type | TEXT | NOT NULL |
| target_id | TEXT | NULL |
| details_json | TEXT | NULL (JSON yang telah disamarkan) |
| created_at | TEXT | NOT NULL (RFC 3339 UTC) |

### `connectors`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL, UNIQUE |
| type | TEXT | NOT NULL, CHECK (`type IN ('postgres','clickhouse','local_file')`) |
| host | TEXT | NULL |
| port | INTEGER | NULL |
| database_name | TEXT | NULL |
| schema_name | TEXT | NULL |
| username | TEXT | NULL |
| password_ciphertext | BLOB | NULL (ciphertext `AES-256-GCM` + auth tag) |
| password_nonce | BLOB | NULL (nonce acak 12-byte) |
| key_id | TEXT | NULL (hex dari 8 byte pertama SHA-256(master key); mendukung rotasi di masa depan) |
| tls | INTEGER | NOT NULL DEFAULT 0 |
| status | TEXT | NOT NULL DEFAULT 'disconnected' |
| last_error | TEXT | NULL |
| last_tested_at | TEXT | NULL |
| created_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| created_at | TEXT | NOT NULL |
| updated_at | TEXT | NOT NULL |

### `data_source_tables`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` ON DELETE CASCADE |
| schema_name | TEXT | NOT NULL |
| name | TEXT | NOT NULL |
| table_type | TEXT | NOT NULL |
| file_path | TEXT | NULL (path relatif Parquet di bawah `CALMA_DATA_DIR/parquet/` untuk `local_file`) |
| is_queryable | INTEGER | NOT NULL DEFAULT 1 |
| row_count | INTEGER | NULL |
| columns_json | TEXT | NOT NULL (array JSON metadata kolom) |
| updated_at | TEXT | NOT NULL |

*(Unique constraint pada `(connector_id, schema_name, name)`.)*

### `sync_pipelines`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL, UNIQUE |
| source_connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` |
| source_schema | TEXT | NOT NULL |
| source_table | TEXT | NOT NULL |
| target_connector_id | TEXT | NOT NULL, REFERENCES `connectors(id)` |
| target_database | TEXT | NOT NULL |
| target_table | TEXT | NOT NULL |
| primary_key_json | TEXT | NOT NULL (array JSON nama kolom PK) |
| mode | TEXT | NOT NULL, CHECK (`mode IN ('full_snapshot','incremental')`) |
| cursor_column | TEXT | NULL (wajib saat `mode = 'incremental'`) |
| cursor_type | TEXT | NULL, CHECK (`cursor_type IN ('timestamp','int64','text')`) |
| last_cursor_value | TEXT | NULL (ISO-8601 UTC kanonik / string integer / teks) |
| schema_policy | TEXT | NOT NULL, CHECK (`schema_policy IN ('auto_add_nullable','pause_and_warn')`) |
| target_schema_snapshot_json | TEXT | NULL (signature kolom Arrow terakhir yang di-sync) |
| batch_size | INTEGER | NOT NULL DEFAULT 10000 |
| cursor_lookback_seconds | INTEGER | NOT NULL DEFAULT 0 (API menerapkan 300 untuk cursor `timestamp`) |
| cursor_safety_lag_seconds | INTEGER | NOT NULL DEFAULT 0 |
| exclude_columns_json | TEXT | NOT NULL DEFAULT '[]' |
| created_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| created_at | TEXT | NOT NULL |
| updated_at | TEXT | NOT NULL |

### `sync_runs`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| pipeline_id | TEXT | NOT NULL, REFERENCES `sync_pipelines(id)` ON DELETE CASCADE |
| run_seq | INTEGER | NOT NULL (monotonik per pipeline; ditulis ke ClickHouse sebagai `_calma_version`) |
| status | TEXT | NOT NULL, CHECK (`status IN ('queued','running','success','failed','paused_schema_drift')`) |
| rows_read | INTEGER | NOT NULL DEFAULT 0 |
| rows_written | INTEGER | NOT NULL DEFAULT 0 |
| bytes_written | INTEGER | NOT NULL DEFAULT 0 |
| rows_skipped_null_cursor | INTEGER | NOT NULL DEFAULT 0 |
| worker_id | TEXT | NULL |
| heartbeat_at | TEXT | NULL (RFC 3339 UTC; lease sesuai FR-19) |
| cursor_before | TEXT | NULL |
| cursor_after | TEXT | NULL |
| error_summary | TEXT | NULL |
| triggered_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| started_at | TEXT | NULL |
| finished_at | TEXT | NULL |
| created_at | TEXT | NOT NULL |

*(Unique constraint pada `(pipeline_id, run_seq)`. Partial unique index pada `(pipeline_id) WHERE status IN ('queued','running')` menegakkan paling banyak satu run aktif per pipeline di level database, yang menopang EC-10.)*

### `workspace_branches`
| Field | Tipe | Constraint |
|---|---|---|
| name | TEXT | PRIMARY KEY (Spec 01: hanya `main`) |
| head_commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` (NULL hanya sebelum commit pertama) |
| updated_at | TEXT | NOT NULL |

### `workspace_commits`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| branch | TEXT | NOT NULL DEFAULT 'main', REFERENCES `workspace_branches(name)` |
| parent_commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` |
| author_id | TEXT | NOT NULL, REFERENCES `users(id)` |
| message | TEXT | NOT NULL |
| content_hash | TEXT | NOT NULL (hex SHA-256 dari entri tree terurut) |
| created_at | TEXT | NOT NULL |

### `asset_blobs` (content-addressed, immutable)
| Field | Tipe | Constraint |
|---|---|---|
| hash | TEXT | PRIMARY KEY (hex SHA-256 dari JSON kanonik) |
| asset_type | TEXT | NOT NULL, CHECK (`asset_type IN ('dataset','metric','chart','dashboard')`) |
| canonical_json | TEXT | NOT NULL |

### `commit_tree_entries`
| Field | Tipe | Constraint |
|---|---|---|
| commit_id | TEXT | NOT NULL, REFERENCES `workspace_commits(id)` |
| asset_type | TEXT | NOT NULL |
| asset_id | TEXT | NOT NULL |
| blob_hash | TEXT | NOT NULL, REFERENCES `asset_blobs(hash)` |

*(Primary key `(commit_id, asset_type, asset_id)`. HIPOTESIS (belum diuji): satu tree penuh per commit membutuhkan sekitar 500 baris × ~150 byte ≈ 75 KB per commit pada 500 aset. Jika benchmark NFR-2 menunjukkan hal ini terlalu berat pada 2.000 commit, beralih ke delta tree. Ukur di M4 sebelum mengoptimasi.)*

### `workspace_asset_changes`
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| commit_id | TEXT | NOT NULL, REFERENCES `workspace_commits(id)` |
| asset_type | TEXT | NOT NULL, CHECK (`asset_type IN ('dataset','metric','chart','dashboard')`) |
| asset_id | TEXT | NOT NULL |
| action | TEXT | NOT NULL, CHECK (`action IN ('create','update','delete')`) |
| before_blob_hash | TEXT | NULL, REFERENCES `asset_blobs(hash)` |
| after_blob_hash | TEXT | NULL, REFERENCES `asset_blobs(hash)` |

*(Index pada `(asset_type, asset_id, commit_id)`, sehingga blame hanya menelusuri rantai perubahan satu aset, bukan seluruh riwayat. Commit tidak pernah dihapus, sehingga tidak ada `ON DELETE CASCADE`.)*

### `datasets` / `metrics` / `charts` / `dashboards` (materialisasi HEAD dari `main`)
| Field | Tipe | Constraint |
|---|---|---|
| id | TEXT | PRIMARY KEY (UUID) |
| name | TEXT | NOT NULL |
| definition_json | TEXT | NOT NULL (payload aset kanonik tervalidasi; sama dengan `asset_blobs.canonical_json` pada `blob_hash`) |
| blob_hash | TEXT | NOT NULL, REFERENCES `asset_blobs(hash)` |
| head_commit_id | TEXT | NOT NULL, REFERENCES `workspace_commits(id)` (commit terakhir yang mengubah aset ini) |
| published_commit_id | TEXT | NULL, REFERENCES `workspace_commits(id)` (**hanya `dashboards`**; lihat FR-15) |
| updated_by | TEXT | NOT NULL, REFERENCES `users(id)` |
| updated_at | TEXT | NOT NULL |

*(Tabel-tabel ini adalah cache yang dapat dibangun ulang dari tree HEAD `main` untuk pembacaan cepat. Commit tree adalah sumber kebenaran utama. Aset yang dihapus dihilangkan dari sini, tetapi blob-nya tetap direferensikan oleh commit lama.)*

---

## Di Luar Cakupan (Out of Scope)

- OS-1: **Eksekusi `dbt-core` dan parsing lineage `manifest.json`** — ditunda ke Spec 02 agar Spec 01 tetap dapat diverifikasi tanpa tooling Python eksternal.
- OS-2: **Penjadwalan cron, dependensi DAG, retry, dan backfill** — ditunda ke Spec 03; run sync di Spec 01 dipicu secara manual melalui API/UI.
- OS-3: **Notebook bawaan SQL+Python (`.ipynb`), kernel Python Arrow IPC, dan Model Registry** — ditunda ke Spec 04.
- OS-4: **Streaming CDC (logical replication `pgoutput` + checkpointing LSN)** — ditunda ke Spec 05; Spec 01 menghadirkan sync batch/incremental Arrow terbatas dengan `ReplacingMergeTree(_calma_version, _calma_is_deleted)`.
- OS-5: **Pembuatan multi-branch, Merge Request, resolusi konflik 3-way structural merge, Semantic Contract Impact Gate, dan ekspor Git YAML** — ditunda ke Spec 06; Spec 01 menghadirkan commit immutable single-branch (`main`), diff, blame, dan rollback.
- OS-6: **Koordinasi worker terdistribusi multi-host** — role `api` dan `worker` di Spec 01 berbagi satu SQLite WAL host dan `CALMA_DATA_DIR`; worker multi-host memerlukan metadata store PostgreSQL di fase mendatang.
- OS-7: **Konektor tambahan (MySQL, BigQuery, Snowflake, Redshift, S3), backend opsional DuckDB, dan AST metric lintas dialect yang portabel** — ditunda sampai Spec 01 lulus terhadap PostgreSQL, ClickHouse, dan CSV/Parquet lokal.
- OS-8: **Presence kursor multi-user real-time melalui WebSocket** — dikecualikan dari Spec 01.
- OS-9: **Penghapusan kode lama Next.js/Prisma** — `lentera-bi-platform-source/` dibiarkan utuh sebagai referensi hingga pengecekan paritas Spec 06.
- OS-10: **Caching hasil query untuk dashboard** — setiap pemuatan viewer di Spec 01 melakukan query langsung ke sumber (dibatasi oleh NFR-4). Cache dengan key `(published_commit_id, chartId, filters)` ditunda ke Spec 03, tempat task refresh dapat menginvalidasinya.
- OS-11: **Endpoint pembatalan run sync** — Spec 01 mengandalkan timeout dan pemulihan lease FR-19. Pembatalan eksplisit hadir bersama orkestrator Spec 03.
- OS-12: **Command rotasi master key** — `key_id` disimpan sejak hari pertama (FR-3). Command re-enkripsi `calma rotate-master-key` ditunda.
- OS-13: **Persistensi draft di sisi server** — state Undo/Redo yang belum disimpan hanya hidup di sesi browser. Editor WAJIB memberi peringatan pada `beforeunload` saat ada perubahan yang belum di-commit.

---

## Amendment (2026-12-20, Milestone M1)

The `ApiError.code` union above gained three codes: `NOT_IMPLEMENTED`,
`METHOD_NOT_ALLOWED` and `INTERNAL_ERROR`.

- `NOT_IMPLEMENTED` is required because the Milestone M2–M4 route stubs
  answer `501` while their feature is not implemented yet.
- `METHOD_NOT_ALLOWED` is required because axum answers a method mismatch
  (`405`) on an existing route.
- `INTERNAL_ERROR` is required because an internal failure — for example a
  password-hashing failure — must not be reported as a client-side
  validation error: the caller cannot correct it, so the code must say so.

All three answers stay inside the single error envelope
(`{"error": {"code", "message", "details"?}}`) so that a client can classify
every failure of the API with the same code list. No other part of this spec
changes.
