# 01 — DataGrip Feature Reference (`rudmes` Parity Guide)

Dokumen ini merangkum permukaan fitur, alur kerja (workflow), dan karakteristik arsitektur IDE database modern dengan **JetBrains DataGrip** sebagai **referensi konseptual** bagi pengembangan **`rudmes`**.

> **Catatan Referensi:** Seluruh deskripsi di bawah ini disusun sebagai acuan desain fungsional dan ergonomika developer. `rudmes` diimplementasikan secara independen dari nol dalam **Rust + GPUI** tanpa menyalin kode sumber, aset visual, maupun mekanisme proprietary milik pihak ketiga.

---

## 1. Perbandingan Pendekatan Arsitektur

IDE database berbasis JVM dan browser embedded cenderung membawa beban memori idle yang tinggi karena kombinasi beberapa layer runtime sekaligus. Tabel berikut merangkum motivasi teknis desain `rudmes`:

| Dimensi | IDE Database Berbasis JVM (Tipikal) | Pendekatan `rudmes` (Rust + GPUI) |
| :--- | :--- | :--- |
| **Runtime** | JVM + Garbage Collector + ecosystem plugin besar | Single native binary Rust (`panic = "abort"`, LTO) |
| **UI & Rendering** | Toolkit desktop tradisional + browser embedded (Chromium) untuk geo/web views | GPU-native **GPUI 0.3.0** (Metal / DirectX / Vulkan), zero Chromium |
| **Driver Database** | Driver JDBC (sering di proses JVM terpisah per koneksi) | Driver async native Rust in-process (`tokio-postgres`, `mysql_async`, `rusqlite`, `tiberius`, `mongodb`, `redis`, `reqwest`, `duckdb`) |
| **Penyimpanan Katalog** | Cache index di memori / struktur JVM | **SQLite WAL + FTS5** disk-backed (`catalog.db`) |
| **AI & Ekstensibilitas** | Model lokal berat aktif permanen | **Opt-in & lazy-loaded** (`rudmes-ai` & `rudmes-mcp`), 0 MB overhead saat nonaktif |
| **Grid Penyimpanan Data** | Array objek ter-box di heap | **`ChunkedColumnStore`** (chunk 4.096 baris, bitmap null, lazy LOB > 4 KiB, `mimalloc` eager decommit) |

---

## 2. Taksonomi Fitur Referensi (`rudmes` Subsistem)

### 2.1 Connectivity, Drivers & Security
- **Tier-1 Open-Source & Core Relational:** PostgreSQL (serta keluarga kompatibel CockroachDB, Redshift, Greenplum, YugabyteDB), MySQL & MariaDB (serta TiDB, SingleStore), SQLite, DuckDB.
- **Tier-2 Enterprise, Cloud OLAP & NoSQL:** Microsoft SQL Server & Azure SQL, ClickHouse, MongoDB & DocumentDB, Redis & Valkey.
- **Tier-3 Warehouse & Distributed Seams (feature-gated):** Cassandra/ScyllaDB, Oracle, BigQuery, Snowflake, Trino.
- **Manajemen Koneksi:** template koneksi, parser URL/connection string (`postgres://`, `mysql://`, `sqlite://`, `jdbc:...`), file lokal langsung (`.sqlite`/`.duckdb`/`.csv`), impor `dataSources.xml` non-secret, demo database, dan DDL Data Source (folder `.sql` migrasi sebagai katalog virtual).
- **Keamanan & Jaringan:** OS Keychain (`keyring` + `zeroize`), TLS/SSL (`rustls`: `disable`, `prefer`, `require`, `verify-ca`, `verify-full`), SSH Tunneling (`russh`, `known_hosts` TOFU verification & anti-MITM), mode Read-Only, idle auto-disconnect, startup script, **Environment Color Coding** (Production / Staging / Development / Local), single vs multi-session, kontrol transaksi Auto vs Manual, serta pemisahan konfigurasi Global vs Workspace.

### 2.2 Introspection, Catalog Model & Database Explorer
- **3-Level Introspection:** Level 1 (nama objek saja), Level 2 (kolom, tipe, PK/FK, indeks, constraints), Level 3 (source body view/routine/trigger), dan Auto + **Fragment Refresh** per objek/schema.
- **Persistent Disk-Backed Catalog:** metadata tersimpan di SQLite WAL + FTS5 sehingga explorer dan autocomplete bekerja instan dan offline.
- **Database Explorer:** hierarki folder/grup → data source → catalog → schema → tables/views/routines/triggers/sequences/indexes, filter regex, schema visibility toggle, **Virtual Foreign Keys** berbasis konvensi nama (`<table>_id`), context menu lengkap (`Refresh`, `Jump to Data`, `Copy/Open DDL`, `New Console`, `Truncate`, `Drop`, `Comment`).
- **Navigasi Cepat:** `GotoDatabaseObject` (`Cmd+O` via FTS5), `FullTextSearch` lintas tabel, dan sinkronisasi 2 arah Editor ↔ Explorer (`ScrollFromEditor`, `SelectInDatabaseView`).

### 2.3 SQL Language Engine, Console & Intelligence
- **Smart Execution:** execute statement di caret (`Cmd+Enter`), execute selection, execute entire script, dialect-aware statement splitter (`--`, `/* */`, Postgres `$$`, MySQL `DELIMITER`, `BEGIN..END`), parameterized queries (`:name`, `$1`, `?`, `${var}`), server-side cancellation (`Cmd+F2`), streaming multi-result-set, dan SQL Notebook Mode (Markdown + SQL inline).
- **Explain Plan & Observability:** pohon visual & metrik cost/rows/actual time (`EXPLAIN` / `EXPLAIN ANALYZE`), persistent FTS5 query history (`Cmd+Alt+E`), audit log append-only (`ShowSQLLog`), dan error-to-line jump.
- **Safety & Semantic Inspections:** `SqlWithoutWhere`, `SqlSideEffects` (Read-Only guard), `SqlDropIndexedColumn`, `SqlAddNotNullColumnWithoutDefault`, `SqlResolve`, `SqlAmbiguousColumn`, `SqlShadowingAlias`, `SqlInsertValuesCount`, `SqlInsertNullIntoNotNull`, `SqlInsertIntoGeneratedColumn`, `SqlShouldBeInGroupBy`, `SqlDerivedTableAlias`, `SqlJoinWithoutOn`, dan inspeksi kualitas query lainnya.
- **Quick-Fix Intentions & Refactoring:** `PreviewDmlAsSelect`, `ExpandColumnList` (`SELECT *`), qualify/unqualify/quote/unquote identifier, introduce/inline alias, extract/inline CTE, konversi `OR ↔ IN`, `BETWEEN ↔ >=/<=`, `GROUP BY ↔ DISTINCT`, SQL Formatter (`Cmd+Alt+L`), dan 14 SQL Live Templates.
- **Opt-In AI / Copilot:** ghost-text inline completion (`Tab`, `Cmd+Right`, `Esc`, debounce 250 ms), GitHub Copilot LSP (`copilot-language-server` lazy-spawn + idle auto-shutdown), serta BYOK (`OpenAI`/`Anthropic`/`Gemini`/`Ollama`) dengan schema-only privacy guard.

### 2.4 Data Grid, Inline Editing, Extractors & Viewers
- **View Modes & Navigasi:** Table View virtualized, Transpose View, Single Record View, Chart View, Pagination server-side (`First`/`Prev`/`Next`/`Last`, `CountRows`, `GotoRow`), Column Management (`Cmd+F12`, pin/hide/reorder/copy names & types).
- **Filter, Sort & Analitik:** server-side `WHERE` & `ORDER BY` bar, client-side local filter & multi-column sort, `FindInGrid`, heatmap coloring, statistics panel, multi-cell selection & `CompareCells` diff.
- **Inline Editing Transaksional:** staged mutation tracker (`AddRow`/`CloneRow`/`DeleteRows`/update), quick actions (`SetNull`, `SetDefault`, `UUID`, `NOW`, SQL expression), Undo/Redo penuh, `PreviewDml` sebelum submit, commit/rollback aman.
- **Specialized Viewers:** Value Editor panel (pretty JSON/XML/SQL/HTML, soft wrap), Binary/LOB/Image Viewer (preview gambar native, dimensi PNG/GIF, Hex+ASCII dump, `Load File`, `Save LOB`, `Load Full`), navigasi Foreign Key (`GotoReferenced`/`GotoReferencing`), Geo Viewer (WKT vector SVG tanpa Chromium), dan Table Content Diff.
- **Extractors & Aggregators:** 14+ format bawaan (`CSV`, `TSV`, `JSON`/`JSONL`, `XML`, `HTML`, `Markdown`, `Pretty ASCII`, `SQL-Insert`, `SQL-Insert-Multirow`, `SQL-Update`, `WHERE-Clause`, `One-Row`, `Python DataFrame`, `XLSX`), sandboxed custom scriptable extractors/aggregators, serta 10 built-in column aggregators (`AVG`, `SUM`, `MIN`, `MAX`, `COUNT`, `COUNT_NUMS`, `MEDIAN`, `ROWS`, `COLS`, `CV`).

### 2.5 Schema Editor, Diff, Import/Export & CLI Dump
- **Visual Modify Table / Object & Grants:** live generated DDL preview (`CREATE`/`ALTER`, termasuk rebuild plan SQLite), eksekusi langsung atau buka di console, serta staging panel (`Database Changes`).
- **Schema Diff & Migration Script Generator:** perbandingan struktural 2 arah lintas schema/DDL Data Source dan dump objek ke folder `.sql` siap Git.
- **Import Data Wizard & Cross-DB Copy:** streaming importer `CSV`/`TSV`/`JSON`/`JSONL`/`Excel .xls/.xlsx`, inferensi tipe otomatis, Create/Append/Truncate, batch insert transaksional, serta streaming copy table lintas dialek.
- **Native CLI Dump & Restore Wrapper:** `pg_dump`/`pg_restore`, `mysqldump`/`mysql`, `sqlite3` melalui `Command::args` langsung (tanpa shell `sh -c`, password tidak pernah ditaruh di argumen CLI).

### 2.6 Diagrams (ERD), Charts & MCP
- **ERD Diagrams:** auto-layout Sugiyama, relasi fisik & virtual, analitik graf (neighbourhood, shortest join path, cycles, centrality, auto-clustering), ekspor `Mermaid`, `DOT`, `PlantUML`, `GraphML`, dan `SVG`.
- **Charts:** Bar, Line, Area, Scatter, Pie, dan Histogram native GPU langsung dari result set.
- **Opt-In MCP Server:** nonaktif by default, `stdio`/`127.0.0.1`, Read-Only default + explicit allowlist (`list_data_sources`, `introspect_schema`, `execute_readonly_query`, `export_query_result`).

---

## 3. Pemetaan Seam Arsitektur ke Rust Traits di `rudmes`

| Tanggung Jawab | Padanan Rust Trait / Modul di `rudmes` |
| :--- | :--- |
| Registrasi DBMS, URL pattern, default port, dialect aliases | `DatabaseDriver` & `DriverRegistry` (`rudmes-driver`) |
| Penarikan metadata L1/L2/L3 & fragment refresh | `CatalogIntrospector` (`rudmes-driver`, `rudmes-introspect`) |
| Pemetaan tipe SQL & identifier quoting aman | `TypeSystem` & `quote_ident()` (`rudmes-core`, `rudmes-driver`) |
| Generasi DDL & DML | `DdlGenerator` (`rudmes-driver`, `rudmes-introspect`, `rudmes-grid`) |
| Eksekusi & parsing `EXPLAIN` / `EXPLAIN ANALYZE` | `ExplainProvider` (`rudmes-driver`) |
| Splitting, completion, inspections, intentions, formatting | `rudmes-sql` (`tree-sitter-sequel` + `sqlparser`) |
| Rendering value editor, Hex/Image, Geo vector | `ValueEditorPanel`, `rudmes-grid::lob`, `rudmes-diagram::geo_svg` |
| Serialisasi result set & custom sandboxed extractors | `rudmes-io::extractors`, `rudmes-io::script_extractor` |
| Streaming import & cross-DB copy | `rudmes-io::importer`, `rudmes-io::copy_table` |
