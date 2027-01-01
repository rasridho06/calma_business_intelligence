# Query console Calma perlu membantu menulis

Query console Calma sudah menjalankan SQL dengan pengaman, tetapi belum membantu pengguna menulisnya: tidak ada schema browser, autocomplete, syntax highlighting, riwayat, cancel, maupun export (`calma/web/src/QueryConsole.tsx:143-151`, `:168-218`). Versi yang layak tidak perlu meniru seluruh Apache Superset SQL Lab. Cukup satu editor yang baik dengan CodeMirror 6, schema browser yang bisa diklik, run selection, cancel, draft yang tidak hilang, pesan error yang menunjuk ke lokasinya, dan CSV export. Dua hal pertama tidak butuh endpoint baru, karena API connectors sudah mengirim tabel, kolom, tipe data, primary key, row count dan flag `isQueryable`. Pembeda Calma sebaiknya riwayat query di server, karena tujuan produknya adalah setiap proses ELT/ETL terdokumentasi dan terlacak. Laporan ini bersumber dari dokumentasi, issue dan source code publik serta pembacaan kode Calma per 27 Desember 2026; tidak ada instance alat pembanding yang dijalankan, dan Calma belum diuji ke pengguna.

## Fondasi Calma sudah aman, pengalamannya belum

Yang sudah ada: dropdown connector, input "Max rows" dan "Timeout ms", textarea berisi `SELECT 1 AS ok`, tombol Run query, Ctrl/Cmd+Enter, kotak error dengan code dan message, serta tabel hasil yang menampilkan Arrow type, `NULL`, row count, elapsed ms dan badge truncated (`QueryConsole.tsx:29-31`, `:71-76`, `:155-218`). Di server, endpoint `POST /api/v1/query/execute` hanya untuk admin dan editor, menjalankan SQL AST guard sebelum menyentuh database (`calma/crates/calma-api/src/routes/query.rs:77`, `:118-120`), dan membatasi 60 detik, 50.000 baris, 20 MiB. PostgreSQL dijalankan dalam transaksi `READ ONLY` dengan `statement_timeout` (`calma-connector/src/postgres.rs:620-637`); ClickHouse dengan `readonly=2` dan `max_execution_time` (`calma-connector/src/clickhouse.rs:173-185`). Ini sejalan dengan anjuran Superset sendiri agar pengaman berbasis parsing didampingi akun database read-only ([Superset security](https://github.com/apache/superset/blob/master/docs/admin_docs/security/security.mdx)).

Tiga detail kode memengaruhi desain UX. Pertama, guard menolak lebih dari satu statement (`sqlguard.rs:187-190`), jadi pengguna yang menyimpan beberapa query di satu editor membutuhkan **run selection atau run statement at cursor**. Kedua, guard dan engine ClickHouse memotong spasi di awal SQL (`sqlguard.rs:166`, `clickhouse.rs` sebelum menambahkan `FORMAT ArrowStream`), sehingga posisi error harus dikoreksi dengan offset teks asli dan offset selection. Ketiga, tabel hasil merender semua baris ke DOM (`QueryConsole.tsx:200-213`), padahal server mengizinkan 50.000 baris. HIPOTESIS (belum diuji): render puluhan ribu baris membuat browser lambat; uji dengan query 10.000 dan 50.000 baris lalu ukur waktu render.

## Alat pembanding berbagi pola dasar yang sama

Metabase adalah editor sederhana satu statement dengan sidebar data reference, variables dan snippets ([Metabase glossary](https://www.metabase.com/glossary/native_query_editor)). Redash juga satu query per halaman: schema browser di kiri, editor di atas, hasil di bawah ([QuerySource.jsx](https://github.com/getredash/redash/blob/master/client/app/pages/queries/QuerySource.jsx)). SQL Lab paling dekat ke IDE, dengan tab, history, table preview dan hand-off ke chart ([SqlLab components](https://github.com/apache/superset/tree/master/superset-frontend/src/SqlLab/components)). Dalam tabel berikut, "tidak dicek" berarti riset tidak memverifikasinya, bukan berarti fiturnya tidak ada.

| Fitur | Calma sekarang | Metabase | Superset SQL Lab | Redash | Alat lain |
|---|---|---|---|---|---|
| Schema browser | Belum | Ya, dengan deskripsi dan sample values ([docs](https://www.metabase.com/docs/latest/exploration-and-organization/data-model-reference)) | Ya, dengan preview 100 baris ([constants](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/constants.ts)) | Ya, search dan insert ([docs](https://redash.io/help/user-guide/querying/writing-queries/)) | Snowsight, Databricks: insert ke editor |
| Autocomplete | Belum | Ya ([feature page](https://www.metabase.com/features/sql-editor)) | Ya, berperingkat ([useKeywords](https://github.com/apache/superset/blob/master/superset-frontend/src/SqlLab/components/EditorWrapper/useKeywords.ts)) | Ya ([docs](https://redash.io/help/user-guide/querying/writing-queries/)) | Databricks: paham alias ([docs](https://docs.databricks.com/aws/en/sql/user/sql-editor/write-queries)) |
| Run selection | Belum | Ya ([docs](https://www.metabase.com/docs/latest/questions/native-editor/writing-sql)) | Ya | Ya | ClickHouse Cloud: juga statement at cursor |
| Cancel | Belum | Shortcut ada (bukti lemah, detail tidak dicek) | Ya, best-effort ([docs](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx)) | Ya, dengan timer ([source](https://github.com/getredash/redash/blob/master/client/app/pages/queries/components/QueryExecutionStatus.jsx)) | ClickHouse Cloud: Run berubah jadi Cancel |
| Row limit default | 1.000, terlihat di input | Tabel tampil maks. 2.000 ([docs](https://www.metabase.com/docs/latest/questions/query-builder/editor)) | 1.000, maks. 100.000 ([config](https://github.com/apache/superset/blob/master/superset/config.py)) | 1.000, bisa dimatikan | Databricks: tombol "Run (1000)" ([docs](https://docs.databricks.com/aws/en/sql/user/sql-editor/run-queries)) |
| Query history | Belum | Versi per saved question, maks. 15 ([docs](https://www.metabase.com/docs/latest/exploration-and-organization/history)) | Ya | Tidak dicek | Snowsight: 25 per worksheet, 14 hari ([docs](https://docs.snowflake.com/en/user-guide/ui-snowsight-query)) |
| Saved queries | Belum | Ya | Ya, server-side tabs | Ya, draft lalu publish | ClickHouse Cloud: Cmd/Ctrl+S |
| Multi tab | Belum | Tidak dicek | Ya | Tidak (satu query per halaman) | Databricks: ya |
| Export | Belum | CSV, XLSX, JSON ([docs](https://www.metabase.com/docs/latest/questions/sharing/exporting-results)) | CSV, clipboard | CSV, TSV, Excel | Snowsight: CSV, TSV |
| Format SQL | Belum | Ya, kecuali SQLite dan SQL Server | Ya | Ya | Mode, Databricks: ya |
| Parameter | Belum | `{{var}}` menjadi widget ([docs](https://www.metabase.com/docs/latest/questions/native-editor/sql-parameters)) | Jinja, default mati | `{{name}}` menjadi widget ([docs](https://redash.io/help/user-guide/querying/query-parameters/)) | Databricks: widgets |

Irisan kolom-kolom itu jelas: schema browser, autocomplete, run selection dan export adalah standar. Yang membedakan alat lain adalah fitur seperti validasi dan estimasi biaya sambil mengetik di BigQuery ([docs](https://docs.cloud.google.com/bigquery/docs/running-queries)), statistik kolom otomatis di Snowsight, atau cell inspector di ClickHouse Cloud ([docs](https://clickhouse.com/docs/integrations/sql-clients/sql-console)). Fitur tingkat ini bisa menunggu.

## Keluhan pengguna menunjukkan apa yang tidak boleh ditiru

Keluhan yang berulang bukan soal fitur yang kurang canggih, melainkan **pekerjaan hilang dan status yang menyesatkan**. Superset pernah kehilangan ketikan saat autosave tab sedang berjalan ([#46016](https://github.com/apache/superset/issues/46016)). Stop di Superset bisa menampilkan "Query was stopped" walaupun engine tetap menjalankannya ([docs](https://github.com/apache/superset/blob/master/docs/docs/using-superset/exploring-data.mdx)). Menjalankan beberapa statement hanya menampilkan hasil terakhir ([#43067](https://github.com/apache/superset/discussions/43067)), dan memilih tabel memicu banyak request serta query preview ([#24115](https://github.com/apache/superset/discussions/24115)). Metabase punya bug autocomplete tidak muncul bila ada teks setelah kursor ([#83981](https://github.com/metabase/metabase/issues/83981)), permintaan lama agar lokasi error disorot ([#27468](https://github.com/metabase/metabase/issues/27468)), dan tombol Save yang muncul-hilang tanpa penjelasan ([#80942](https://github.com/metabase/metabase/issues/80942)). Format SQL Redash merusak operator JSON PostgreSQL ([#5644](https://github.com/getredash/redash/issues/5644)).

Aturan desain untuk Calma mengikuti dari sana. Draft harus bertahan saat pindah halaman atau reload. Cancel harus jujur tentang apakah query di warehouse ikut berhenti. Klik tabel tidak boleh otomatis menjalankan query. Hasil terpotong harus menyebut batas yang memotongnya. Penelitian terhadap 165 pemula PostgreSQL menemukan bahwa pesan error paling membantu bila memuat **posisi yang tepat, penjelasan jelas, dan petunjuk perbaikan** ([Taipalus dkk., 2025](https://dbs-research.github.io/pdf/2025_postgresql.pdf)). Nielsen Norman Group menambahkan bahwa error ditampilkan dekat sumbernya dan input pengguna dipertahankan ([NN/g](https://www.nngroup.com/articles/error-message-guidelines/)), dan penantian di atas 10 detik membutuhkan umpan balik ([NN/g](https://www.nngroup.com/articles/response-times-3-important-limits/)). Panel hasil karena itu perlu state yang berbeda: belum dijalankan (dengan contoh query), sedang berjalan (timer dan Cancel), nol baris, error, dibatalkan, dan terpotong.

## Daftar prioritas: sebelas wajib, sisanya menyusul

Semua baris berlabel REKOMENDASI. Kolom dasar menunjukkan bukti dari kode Calma atau alat pembanding; efeknya pada kemudahan pakai belum diuji ke pengguna.

| Prioritas | Fitur | Bentuk minimal | Dasar |
|---|---|---|---|
| Wajib | Editor SQL | CodeMirror 6, syntax highlighting, nomor baris | textarea polos, `QueryConsole.tsx:143` |
| Wajib | Schema browser | Search, expand kolom dan tipe, klik untuk insert; tabel non-queryable ditandai untuk non-admin | API connectors; `sqlguard.rs:552` |
| Wajib | Autocomplete | Tabel dan kolom dari data yang sama, paham alias | API connectors; Redash, Superset, Databricks |
| Wajib | Run selection / statement at cursor | Label tombol berubah, mis. "Run selection" | `sqlguard.rs:187`; Superset, Redash |
| Wajib | Cancel dan timer | Tombol Cancel, elapsed berjalan | Redash, ClickHouse Cloud; `QueryConsole.tsx:139` |
| Wajib | Draft persistence | `localStorage` per user dan connector | `useState` saja, `QueryConsole.tsx:29`; #46016 |
| Wajib | Error yang menunjuk lokasi | Tandai baris/kolom, pertahankan pesan asli, tambah hint | Taipalus; NN/g |
| Wajib | Limit dan truncation jelas | "Run (limit 1.000)", "menampilkan N baris pertama"; timeout masuk menu lanjutan | Databricks, Superset |
| Wajib | Export | Download CSV dan copy dari baris yang sudah dimuat, dengan peringatan bila terpotong | Metabase, Superset, Redash |
| Wajib | Grid tidak membekukan browser | Paginasi atau virtualisasi | `QueryConsole.tsx:200` |
| Wajib | Aksesibilitas keyboard | Fokus bisa keluar dari editor, daftar shortcut terlihat | [WCAG 2.1.2](https://www.w3.org/WAI/WCAG22/Understanding/no-keyboard-trap.html) |
| Sebaiknya | Query history di server | Siapa, kapan, connector, SQL, status, durasi, jumlah baris | tujuan produk; `query.rs:72-150` tidak memanggil pencatatan |
| Sebaiknya | Saved queries | Nama, deskripsi, owner | tujuan produk; semua pembanding |
| Sebaiknya | Sort kolom dan cell inspector | Sort di client atas baris yang dimuat, diberi keterangan | [NN/g tables](https://www.nngroup.com/articles/data-tables/); ClickHouse Cloud |
| Sebaiknya | Format SQL | Bisa di-undo, diuji pada operator per dialect | Redash #5644 |
| Sebaiknya | Multiple tabs | Draft lokal per tab | Superset, Databricks |
| Nanti | Parameter `{{var}}`, snippets, chart dari hasil | Widget bertipe, bukan Jinja | Metabase, Redash |
| Nanti | AI assist, dry-run/estimasi biaya, statistik kolom | Butuh dukungan backend | BigQuery, Snowsight |

Dua item wajib punya sisi server. **Cancel** di browser saja hanya memutus penantian. Pembacaan `clickhouse.rs` tidak menemukan `query_id` atau cancel, dan apakah query tetap berjalan setelah request diputus belum diketahui. Pengecekannya: jalankan query lambat, putuskan request, lalu periksa `system.processes` di ClickHouse dan `pg_stat_activity` di PostgreSQL. Sampai terbukti, teks UI cukup mengatakan "Berhenti menunggu hasil". **Posisi error** bergantung pada format pesan parser dan tiap engine, yang BELUM DIVERIFIKASI; uji satu syntax error dan satu kolom salah per connector.

Riwayat query menyimpan teks SQL yang dapat berisi data sensitif pada literal. Karena admin boleh membaca tabel non-queryable, riwayat sebaiknya hanya terlihat oleh pemiliknya dan admin, dengan masa simpan yang ditentukan di spec. Aturan snippet Metabase, di mana semua pengguna native query bisa mengubah snippet dan perubahannya menjalar ke semua pemakai ([docs](https://www.metabase.com/docs/latest/questions/native-editor/snippets)), jangan ditiru begitu saja untuk saved queries.

## CodeMirror 6 paling pas untuk single binary

Bundle JS Calma sekarang 948.109 byte minified, dengan dependency hanya react, react-dom dan echarts. Pengukuran lokal pada 27 Desember 2026 (esbuild, minify, gzip -9, React di luar bundle) menghasilkan:

| Pustaka (lisensi) | Minified | Gzip | Autocomplete schema |
|---|---|---|---|
| [CodeMirror 6 + lang-sql](https://www.npmjs.com/package/@codemirror/lang-sql) (MIT) | 453.832 byte | **149.795 byte** | Bawaan, lewat opsi `schema` ([README](https://raw.githubusercontent.com/codemirror/lang-sql/main/README.md)) |
| [Ace](https://www.npmjs.com/package/ace-builds) (BSD-3-Clause) | 596.711 byte | 168.129 byte | Custom completer |
| [Monaco](https://www.npmjs.com/package/monaco-editor), API + pgsql (MIT) | 2.860.277 byte + worker 345.725 | 749.131 byte + worker 102.247 + CSS 14.387 | Harus ditulis sendiri |

Build Ace dan CodeMirror tidak identik fiturnya, jadi selisih keduanya hanya indikatif. Selisih terhadap Monaco jauh lebih besar, sejalan dengan Sourcegraph yang memangkas JavaScript halaman pencarian setelah pindah dari Monaco ke CodeMirror ([Sourcegraph](https://sourcegraph.com/blog/migrating-monaco-codemirror)). **Pilih CodeMirror 6**. Ia tidak menahan tombol Tab secara default ([CodeMirror](https://codemirror.net/examples/tab/)), sedangkan Monaco menahannya ([Monaco guide](https://github.com/microsoft/monaco-editor/wiki/Monaco-Editor-Accessibility-Guide)). Bila Tab dipakai untuk indent, tampilkan petunjuk "Esc lalu Tab untuk keluar". Angka di atas tetap menambah sekitar separuh ukuran bundle sekarang dalam bentuk minified, jadi muat editor secara lazy hanya di halaman console.

lang-sql menyediakan dialect PostgreSQL tetapi tidak ClickHouse atau DataFusion. Pakai PostgreSQL untuk PostgreSQL, dan untuk dua lainnya mulai dari dialect standar atau PostgreSQL lalu tambah kata kunci lewat `SQLDialect.define`. Ini hanya memengaruhi highlighting dan saran; validasi tetap di server. Untuk grid, mulai dari paginasi tanpa dependency baru. Bila scroll panjang dibutuhkan, [`@tanstack/react-virtual`](https://tanstack.com/virtual/latest) menambah 13.507 byte gzip pada pengukuran yang sama, sedangkan canvas grid Glide menambah 107.753 byte. Ukuran pustaka format SQL belum diukur.

## Conclusion

Jarak Calma ke console yang layak sebagian besar ada di frontend: metadata schema sudah tersedia dan pengaman server sudah berjalan. Pekerjaan bisa dibagi dua. Tahap pertama adalah semua item wajib, dengan cancel di server dan format posisi error diperiksa lebih dulu karena keduanya menentukan apa yang boleh dijanjikan UI. Tahap kedua adalah history dan saved queries di server.

Peluang Calma bukan menjadi IDE yang lebih lengkap daripada SQL Lab, melainkan console yang jejaknya tercatat: siapa menjalankan apa, pada connector mana, dengan hasil apa, lalu query yang berguna diberi nama dan penjelasan. Yang belum terjawab oleh riset ini: siapa pengguna console sebenarnya (analis yang fasih SQL atau editor yang sesekali), dan berapa baris yang biasa mereka butuhkan. Jawaban keduanya menentukan seberapa cepat parameter widget dan virtualisasi grid perlu masuk.
