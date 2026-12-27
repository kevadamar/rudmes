# 02 — Architecture & Implementation Plan: `rudmes` (DBMS with Rust + GPUI)

> Dokumen desain arsitektur untuk membangun **`rudmes`** — desktop DBMS native berbasis **Rust + GPUI** dengan **JetBrains DataGrip** sebagai referensi fitur dan konsumsi memori idle rendah.

---

## 1. Tujuan & Hard Engineering Budgets

Alasan utama membangun `rudmes` adalah menghilangkan beban memori idle DataGrip (**3.25 GB bundle**, JVM Heap + 512 MB CodeCache + Metaspace + JCEF Chromium 336 MB + Local ML 700+ MB + subprocess JDBC JVM per koneksi) tanpa mengorbankan pengalaman power-user DataGrip.

### 1.1 Resource & Performance Budgets (Hard Gates)

| Skenario Pengukuran (macOS Apple Silicon) | Target Budget `rudmes` | Cara Verifikasi |
| :--- | :--- | :--- |
| **Cold Startup → First Frame** | **< 250 ms** | Instrumentation timestamp `main()` → `Window::render` pertama |
| **Idle RAM (Workspace terbuka, 0 koneksi aktif)** | **< 45 MB Rust heap / < 75 MB `phys_footprint`** (macOS Retina 2×*) | `footprint` / `ps -o rss=` setelah 60 detik idle |
| **Idle RAM (10 DataSource tersimpan + 5,000 tabel di disk cache, 0 koneksi aktif)** | **< 60 MB RSS** | Catalog di-query on-demand dari disk (`redb`/SQLite), tidak di-load semua ke RAM |
| **Active RAM (3 koneksi aktif + 100,000 baris × 20 kolom di Data Grid)** | **< 140 MB RSS** | `ChunkedColumnStore` compact + virtualized viewport |
| **Memory Return After Tab Close** | **> 85% memori grid kembali ke OS dalam 5 detik** | Drop `ResultSetArc` + trigger `malloc_zone_pressure_relief` (macOS) |
| **CPU Usage saat Idle** | **< 0.1% CPU (0 wakeups/detik saat tak ada animasi/query)** | GPUI event-driven redraw (tidak ada polling loop!) |
| **Grid & Editor Frame Rate** | **120 FPS (frame time < 8.3 ms)** | ProMotion display profiling pada 1M-row virtual grid |
| **Release Binary Size (macOS arm64, Tier-1+2 drivers)** | **< 45 MB** | `ls -lh target/release/rudmes` |

> `*` Di macOS Apple Silicon Retina 2× (`1360×860` = `2720×1720`), swapchain GPU Metal (`IOSurface`) saja memakan **~36 MB** di luar heap aplikasi; oleh karena itu gate idle diukur terpisah antara **Rust/malloc heap** dan total **`phys_footprint`**.

---

## 2. Verified Technology Stack (Rust 1.97+ / Dec 2026)

Seluruh versi crate di bawah ini telah diverifikasi langsung terhadap registry **crates.io** dan toolchain lokal (`rustc 1.97.1`, `cargo 1.97.1`, macOS `arm64`):

| Layer | Crate / Teknologi | Versi Terverifikasi | Peran di `rudmes` |
| :--- | :--- | :--- | :--- |
| **GPU UI Framework** | `gpui` + `gpui_platform` | `0.3.0` | Native Metal/DirectX/Vulkan GPU rendering, layout Flexbox/Grid, event-driven redraw |
| **Desktop Component Kit** | `gpui-component` | `1.1.0` | Dockable panels, split panes, virtualized tables/lists, tabs, modals, command palette, rope editor (`ropey`), tema |
| **Async Runtime** | `tokio` | `1.55.0` | Multi-thread async runtime untuk driver DB, SSH tunnel, streaming query, cancelation |
| **SQL Lexer & Highlighter** | `tree-sitter` + `tree-sitter-sequel` | `0.27.3` / `0.3.13` | Incremental 120 FPS syntax highlighting, code folding, statement boundary detection |
| **Multi-Dialect SQL Parser** | `sqlparser` | `0.64.0` | Parsing AST lintas dialek (PG, MySQL, SQLite, MSSQL, DuckDB, ClickHouse, Snowflake, BigQuery, Oracle) untuk inspections, DML preview, refactoring |
| **Embedded Metadata & History DB** | `rusqlite` / `redb` | `0.44.0` / `5.0.1` | Disk-backed catalog cache (L1/L2/L3), query history FTS5, workspace state, bookmarks |
| **Tier-1 Drivers** | `tokio-postgres` (`0.7.19`), `mysql_async` (`0.37.1`), `rusqlite` (`0.44.0`) | Native Rust / C-static | PostgreSQL (+ Cockroach/Redshift/Greenplum/Yugabyte), MySQL (+ MariaDB/TiDB/SingleStore), SQLite |
| **Tier-2 Drivers** | `duckdb` (`1.20001.0`), `tiberius` (`0.13.0`), `mongodb` (`3.11.0`), `redis` (`1.8.5`), `clickhouse` (`0.15.3`) | Native / Embedded | DuckDB (+ direct Parquet/CSV/JSON & cross-DB join!), MSSQL/Azure SQL, MongoDB, Redis/Valkey, ClickHouse |
| **Tier-3 Drivers (Feature-Gated)** | `scylla` (`1.10.0`), `oracle` (`0.6.3`), HTTP REST drivers (BigQuery, Snowflake, Trino, DynamoDB) | Optional Cargo features | Aktif sesuai kebutuhan agar binary utama tetap ramping |
| **SSH Tunneling & TLS** | `russh` (`0.67.1`), `rustls` (`0.23.49`), `tokio-rustls` (`0.26.6`) | Pure Rust | SSH bastion/jump-host local port forwarding, `~/.ssh/config`, SSH agent, SSL/TLS tanpa OpenSSL bloat |
| **Credentials & Security** | `keyring` (`4.2.0`), `zeroize` (`1.9.2`) | Native Rust | Integrasi native macOS Keychain + zeroization secret buffer di RAM |
| **Error & Observability** | `thiserror` (`2.0.24`), `anyhow` (`1.0.105`), `tracing` (`0.1.45`), `tracing-appender` (`0.2.6`) | Native Rust | Typed error handling dengan remediation hints, structured spans & rotating log ber-redaction |
| **Import / Export I/O** | `csv` (`1.4.0`), `calamine` (`0.41.0`), `rust_xlsxwriter` (`0.107.0`), `serde_json` (`1.0.157`) | Native Rust | Streaming CSV/TSV, baca `.xls`/`.xlsx`, tulis `.xlsx`, JSON/JSONL |
| **Diff & Geospatial** | `similar` (`3.3.0`), `wkt` (`0.15.0`), `geo` (`0.34.0`) | Pure Rust | Cell diff, Schema DDL diff, Table content diff, WKT/GeoJSON parsing & vector rendering |
| **Optional MCP Server** | `rmcp` | `3.17.0` | Opt-in MCP stdio/HTTP server (`DatabaseToolset` parity) — **mati by default** (0 RAM saat tidak aktif!) |
| **Optional AI / Copilot LSP** | `lsp-types` (`0.97.0`), `reqwest` (`0.13.5`) | Native Rust | Opt-in lazy **GitHub Copilot** (`copilot-language-server` LSP) & BYOK FIM/SQL Assistant (OpenAI/Anthropic/Gemini/Ollama) — **0 MB RAM saat nonaktif/idle** |
| **Synchronization** | `parking_lot` | `0.13.0` | Low-overhead mutex/rwlock untuk shared catalog handles |

---

## 3. Cargo Workspace & Deep Module Topology

Desain mengikuti prinsip **deep modules** (interface kecil & stabil, kompleksitas disembunyikan di dalam crate) serta batas abstraksi yang terbukti matang dari analisis 116 extension points DataGrip:

```text
rudmes/
├── Cargo.toml                         # Workspace root, shared lints, release LTO/strip profile
├── crates/
│   ├── rudmes-core/                   # Domain model murni (zero UI/network deps):
│   │                                  #   DataSourceConfig, DialectId, ObjectId, SqlValue,
│   │                                  #   ColumnarBlock, StagedChangeSet, WorkspaceSettings
│   ├── rudmes-crypto/                 # OS Keychain (keyring), TLS cert loader, SSH key auth
│   ├── rudmes-storage/                # Disk-backed persistence (SQLite WAL + FTS5):
│   │                                  #   CatalogStore (L1/L2/L3), QueryHistoryStore,
│   │                                  #   SqlAuditLog, WorkspaceSessionStore, Bookmarks
│   ├── rudmes-ssh/                    # Pure-Rust SSH tunnel manager (russh):
│   │                                  #   dynamic local port forward, bastion/ProxyJump, keepalive
│   ├── rudmes-driver/                 # Abstraksi driver universal:
│   │                                  #   DatabaseDriver, Session, QueryStream, CancelHandle,
│   │                                  #   CatalogIntrospector, DdlGenerator, ExplainProvider,
│   │                                  #   ConnectionManager (lazy connect + idle reaper!)
│   ├── rudmes-driver-postgres/        # PostgreSQL, CockroachDB, Greenplum, Redshift, Yugabyte
│   ├── rudmes-driver-mysql/           # MySQL 5.7/8/9, MariaDB, TiDB, SingleStore
│   ├── rudmes-driver-sqlite/          # SQLite3 (WAL, PRAGMA introspection, table-rebuild ALTER)
│   ├── rudmes-driver-duckdb/          # DuckDB + Direct CSV/Parquet/JSON + Cross-DB Federation
│   ├── rudmes-driver-mssql/           # MS SQL Server & Azure SQL (tiberius TDS)
│   ├── rudmes-driver-mongo/           # MongoDB & DocumentDB (BSON ↔ TreeTable model)
│   ├── rudmes-driver-redis/           # Redis / Valkey (Key namespace browser + RESP console)
│   ├── rudmes-driver-clickhouse/      # ClickHouse (HTTP/Native + system.* introspection)
│   ├── rudmes-introspect/             # Orchestrator 3-Level Introspection (Auto/L1/L2/L3),
│   │                                  #   Fragment Refresh, Virtual FK detector, DDL DataSource parser
│   ├── rudmes-sql/                    # SQL Intelligence Engine:
│   │                                  #   statement splitter, parameter extractor (:p, $1, ?),
│   │                                  #   dialect profiles, schema-aware autocomplete engine,
│   │                                  #   SQL inspections (SqlWithoutWhere, resolve, types, group by),
│   │                                  #   quick-fix intentions (expand *, DML preview, CTE extract),
│   │                                  #   SQL formatter, live templates
│   ├── rudmes-grid/                   # Headless DataGrid Engine:
│   │                                  #   ChunkedColumnStore, pagination, WHERE/ORDER builder,
│   │                                  #   local filter/sort index, staged mutations & DML preview,
│   │                                  #   FK navigation resolver, column stats, table content diff
│   ├── rudmes-io/                     # Extractors (14+ format), 10 Aggregators, Importer pipeline
│   │                                  #   (CSV/TSV/JSON/XLSX + type inference + batch copy),
│   │                                  #   Native CLI Dump/Restore runner (pg_dump, mysqldump, etc.),
│   │                                  #   DataGrip dataSources.xml importer
│   ├── rudmes-diagram/                # ERD Graph model, Sugiyama/layered auto-layout, cycle & path
│   │                                  #   analyzer, Mermaid / DOT / PlantUML / GraphML / SVG exporter
│   ├── rudmes-ai/                     # Optional lazy AI completion & assistant:
│   │                                  #   GitHub Copilot (copilot-language-server LSP + OAuth Device Flow),
│   │                                  #   BYOK FIM/SQL Prompt (OpenAI/Anthropic/Gemini/Ollama via reqwest),
│   │                                  #   schema-only DDL context injector, idle auto-shutdown reaper
│   ├── rudmes-mcp/                    # Optional opt-in MCP server (rmcp) — zero overhead saat off
│   ├── rudmes-ui/                     # GPUI + gpui-component Desktop UI:
│   │                                  #   Workspace Dock, Database Explorer, Multi-tab SQL Console
│   │                                  #   & Notebook Mode, 120 FPS Virtual DataGrid, Value Editor
│   │                                  #   (Text/JSON/Hex/Image/Geo), Schema Editor Dialog,
│   │                                  #   Explain Plan Visualizer, Charts, ERD Canvas, Diff Viewer,
│   │                                  #   Command Palette, Go-to-Object, DataGrip Keymap
│   └── rudmes-app/                    # Binary entrypoint, Tokio↔GPUI bridge, macOS .app bundle,
│                                      #   CLI args, crash handler, RSS telemetry status widget
└── docs/                              # Dokumentasi REA, Arsitektur, dan Todo Tasks
```

### Dependency Flow (Acyclic DAG)

```mermaid
flowchart TD
    APP[rudmes-app] --> UI[rudmes-ui]
    APP --> MCP[rudmes-mcp optional]
    UI --> AI[rudmes-ai optional]
    AI --> STORAGE
    AI --> CRYPTO
    UI --> GRID[rudmes-grid]
    UI --> SQL[rudmes-sql]
    UI --> IO[rudmes-io]
    UI --> DIAG[rudmes-diagram]
    UI --> INTRO[rudmes-introspect]
    UI --> DRV[rudmes-driver]
    MCP --> DRV
    MCP --> INTRO
    MCP --> IO
    GRID --> CORE[rudmes-core]
    SQL --> CORE
    SQL --> STORAGE[rudmes-storage]
    IO --> CORE
    IO --> DRV
    DIAG --> CORE
    DIAG --> STORAGE
    INTRO --> DRV
    INTRO --> STORAGE
    DRV --> CORE
    DRV --> SSH[rudmes-ssh]
    DRV --> CRYPTO[rudmes-crypto]
    DRVP["rudmes-driver-* (pg, mysql, sqlite, duckdb, mssql, mongo, redis, ch)"] --> DRV
    APP --> DRVP
    STORAGE --> CORE
    SSH --> CRYPTO
```

---

## 4. Arsitektur Kunci untuk Memori Idle Ultra-Rendah & Performa 120 FPS

### 4.1 Zero-Idle-Waste Lifecycle (Antitesis DataGrip)
1. **No JVM, No Chromium, No Local ML**: Seluruh kode UI, SQL engine, driver, SSH, dan parser dikompilasi native ke machine code arm64.
2. **Event-Driven Rendering**: GPUI hanya me-render frame ketika state berubah (`cx.notify()`). Saat idle, 0 frame dirender dan 0 CPU timer berputar.
3. **Lazy Connections & Idle Reaper**:
   - Membuka workspace dengan 25 data sources **tidak membuka satu pun TCP socket** sampai user menjalankan query atau menekan Refresh.
   - Configurable **Idle Auto-Disconnect** (mis. 15 menit) menutup socket & SSH tunnel yang menganggur secara otomatis, membebaskan buffer TLS/SSH.
4. **Disk-Backed Catalog Cache (`rudmes-storage`)**:
   - Metadata hasil introspeksi 50.000 tabel disimpan di SQLite WAL lokal (`~/.local/share/rudmes/catalog.db`) dengan indeks B-Tree & FTS5.
   - Database Explorer dan `GotoDatabaseObject` membaca langsung lewat indexed query (< 2 ms) tanpa memuat seluruh model objek ke RAM!
   - Autocomplete hanya memuat kolom tabel yang direferensikan pada statement aktif (LRU cache kecil ~2 MB).
5. **Explicit Memory Reclamation saat Tab Ditutup**:
   - Menutup tab hasil query langsung men-drop `Arc<ChunkedColumnStore>` secara deterministik (RAII Rust, tanpa menunggu GC!), dan pada macOS memanggil `malloc_zone_pressure_relief` jika drop > 16 MB agar RSS segera turun di Activity Monitor.

### 4.2 Compact Columnar Result Store (`ChunkedColumnStore`)
Alih-alih `Vec<Vec<SqlValue>>` (di mana setiap sel adalah enum 24–40 byte + heap `String` terpisah), `rudmes-grid` menyimpan data secara **columnar dalam chunk 4,096 baris**:

- Kolom integer → `Vec<i64>` kontigu + `BitVec` null bitmap (~8.1 bytes/sel vs ~40 bytes di Java boxed `Long`).
- Kolom float/bool/timestamp → `Vec<f64>` / `BitVec` / `Vec<i64>`.
- Kolom string/JSON → `StringArena` (1 buffer `Vec<u8>` kontigu + `Vec<u32>` offset per chunk — **1 alokasi per 4,096 sel**, bukan 4,096 alokasi!).
- Kolom teks/BLOB besar (> 4 KiB) → **Lazy Truncated Preview** di grid; bytes penuh baru ditarik via primary key saat user klik `LoadFullCell` / Value Editor (identik dengan strategi DataGrip `Console.TableResult.LoadFullCell`).
- **Bonus Performa**: Aggregator (`SUM`, `AVG`, `MIN`, `MAX`, `MEDIAN`, `COUNT_NUMS`), heatmap min/max, dan local column filter berjalan SIMD-friendly pada slice kontigu dengan kecepatan jutaan baris per detik!

### 4.3 GPUI Main Thread ↔ Tokio Async Bridge & Query Cancellation
- GPUI memiliki executor foreground/background sendiri; driver Rust (`tokio-postgres`, `mysql_async`, `tiberius`, `russh`, `mongodb`) memerlukan runtime `tokio`.
- `rudmes-app` menjalankan `tokio::runtime::Runtime` ringan (`worker_threads = min(4, num_cpus)`, idle thread parking cepat).
- Setiap operasi DB dikirim lewat helper `TokioBridge::spawn(cx, future)` yang mengembalikan `TaskHandle` + `CancellationToken`.
- **Server-Side Cancellation**: Menekan Stop (`Cmd+F2`) membatalkan token lokal **dan** mengirim sinyal pembatalan native ke server (`tokio_postgres::CancelToken`, MySQL `KILL QUERY <conn_id>`, SQLite `InterruptHandle`, DuckDB interrupt, MSSQL attention packet).
- **Streaming Progressive Grid**: Driver mengalirkan batch chunk pertama (mis. 500 baris) langsung ke `ChunkedColumnStore` sehingga grid tampil dalam < 20 ms meskipun query mengembalikan ratusan ribu baris.

### 4.4 Hybrid SQL Intelligence Engine (`rudmes-sql`)
Untuk mencapai UX sekelas DataGrip tanpa membawa 270 kelas PSI + 91 kelas Stub di RAM:
1. **Layer 1 — `tree-sitter-sequel` (Real-time setiap keystroke, < 1 ms)**:
   - Incremental syntax highlighting per dialek, bracket matching, code folding (CTE/subquery/begin-end), dan pemecahan multi-statement akurat (mengabaikan `;` di dalam string/comment/`$$` dollar-quote Postgres!).
2. **Layer 2 — `sqlparser-rs` + Dialect Profile (Debounced 150 ms di background thread)**:
   - Menghasilkan AST terstruktur untuk:
     - **Safety & Semantic Inspections** (`SqlWithoutWhere`, `SqlResolve`, `SqlAmbiguousColumn`, `SqlShouldBeInGroupBy`, `SqlInsertValuesCount`, `SqlJoinWithoutOn`, `SqlUnusedCte`, dll.).
     - **Quick-Fix Intentions** (`Expand SELECT *`, `Preview UPDATE/DELETE as SELECT`, `Extract/Inline CTE`, `Qualify/Quote Identifiers`, `Convert IN ↔ =`, `Convert JOIN ON ↔ USING`, `Merge/Split INSERT`).
     - **SQL Formatter** (configurable keyword case, indent, comma style, alignment).
3. **Layer 3 — Error-Tolerant Completion Resolver (Saat mengetik SQL belum lengkap)**:
   - Karena parser AST penuh sering gagal saat user baru mengetik `SELECT u. FROM users u`, `rudmes-sql` menyediakan scope scanner ringan yang mengekstrak daftar tabel + alias dari klausa `FROM`/`JOIN`/`WITH` di statement aktif, lalu melakukan lookup indeks instan ke `rudmes-storage` (termasuk saran otomatis kondisi `JOIN ... ON` berbasis FK fisik & virtual!).

### 4.5 Security & Production Safety First
- **Zero Plaintext Secrets**: Password DB, SSH passphrase, dan token cloud disimpan eksklusif di OS Keychain via `keyring` (macOS Keychain Services). File konfigurasi workspace (`workspace.toml` / `datasources.toml`) hanya menyimpan metadata non-sensitif dan referensi key ID sehingga aman di-commit ke Git.
- **Visual Environment Guard**: Setiap Data Source dapat diberi tag warna & badge (Production = merah, Staging = amber, Dev/Local = hijau) yang merambat ke tab SQL, border console, header grid, dan status bar.
- **Read-Only Lock & Destructive Guard**:
  - Data source bertanda `Read-Only` menolak statement mutating di sisi klien sebelum menyentuh jaringan (serta mengirim `SET SESSION CHARACTERISTICS AS TRANSACTION READ ONLY` bila didukung).
  - Statement `DELETE`/`UPDATE` tanpa `WHERE` atau `DROP`/`TRUNCATE` pada environment Production memunculkan konfirmasi eksplisit dengan tombol 1-klik **"Preview as SELECT"**.

### 4.6 Hybrid Autocomplete & Lazy GitHub Copilot / AI Integration (`rudmes-ai`)
Berdasarkan temuan REA, DataGrip memisahkan **native SQL autocomplete** (bawaan `DatabaseTools`), **bundled local AI/ML** (`air-plugin` 356 MB + `fullLine` 307 MB yang memberatkan idle RAM), dan **GitHub Copilot** (plugin eksternal dari JetBrains Marketplace). Di `rudmes`, kita mempertahankan pengalaman autocomplete terbaik tanpa membebani memori idle:
1. **Tier A — Native Schema-Aware SQL Autocomplete (Selalu Aktif, < 10 ms, 0 AI Overhead):**
   - Dijalankan langsung oleh `rudmes-sql` dari disk catalog cache (`rudmes-storage`) untuk tabel, kolom berdasar alias, fungsi dialek, dan smart `JOIN ... ON` berbasis FK fisik & virtual.
2. **Tier B — Optional Lazy GitHub Copilot & BYOK AI Ghost-Text (`rudmes-ai`):**
   - **GitHub Copilot (LSP):** Terhubung ke official `copilot-language-server` via JSON-RPC/LSP (`textDocument/inlineCompletion` + OAuth Device Flow, token di macOS Keychain) — pola arsitektur identik dengan **Zed Editor (GPUI)**.
   - **BYOK Multi-Provider (0 Subprocess):** Mendukung OpenAI, Anthropic, Gemini, Ollama lokal, dan endpoint OpenAI-compatible lewat HTTP streaming `reqwest` untuk ghost-text FIM (*Fill-in-the-Middle*) dan inline SQL prompt (`Cmd+I`: generate/explain/fix SQL dengan diff preview).
   - **Zero-Idle-Waste Guarantee:** Jika tidak diaktifkan → **0 MB RAM & 0 subprocess**. Jika Copilot diaktifkan → `copilot-language-server` baru di-spawn secara **lazy** saat tab SQL Editor pertama dibuka, dan otomatis di-shutdown setelah idle timeout (mis. 15 menit tanpa mengetik) sehingga memori kembali normal saat aplikasi dibiarkan idle.
   - **Privacy-First Schema Context:** Secara default, hanya DDL ringkas dari tabel yang relevan di query aktif yang dikirim sebagai konteks ke Copilot/LLM — **isi data baris (row data) tidak pernah dikirim keluar** tanpa izin eksplisit user.

---

## 5. Pemetaan 1:1 Fitur DataGrip → `rudmes`

| Subsistem DataGrip (Observed via REA) | Implementasi di `rudmes` | Status / Target Fase |
| :--- | :--- | :--- |
| **81 Drivers + 7 Bundled** | Native Rust drivers: Tier-1 (PG/Cockroach/Redshift/Greenplum/Yugabyte, MySQL/MariaDB/TiDB/SingleStore, SQLite), Tier-2 (DuckDB, MSSQL/Azure, MongoDB, Redis, ClickHouse), Tier-3 feature-gated (Scylla/Cassandra, Oracle, HTTP OLAP: BigQuery/Snowflake/Trino) | Phase 1, 6 |
| **SSH Tunneling + SSL/TLS** | `rudmes-ssh` (`russh` pure Rust) + `rustls`, support `~/.ssh/config`, Agent, ProxyJump | Phase 1 |
| **3-Level Introspection + Fragment Refresh + Cache** | `rudmes-introspect` + `rudmes-storage` (SQLite WAL disk cache, Auto/L1/L2/L3 + on-demand fragment refresh + Virtual FK) | Phase 1 |
| **Database Explorer (`DvForest`, 126 actions)** | `rudmes-ui::explorer` — tree grouping/folders, schema visibility filter, regex filter, color coding, quick DDL/Truncate/Drop, `Cmd+O` Goto Object | Phase 1, 4 |
| **Multi-Tab SQL Console + Notebook Mode** | `rudmes-ui::editor` — Rope editor (`gpui-component`), Tree-sitter highlight, statement execution (caret/selection/script), params dialog, cancel, history FTS5, SQL audit log, Notebook inline results | Phase 2, 7 |
| **SQL Intelligence (68 Inspections, 35 Intentions, 14 Templates)** | `rudmes-sql` — schema-aware autocomplete + FK JOIN suggestion, 25+ high-value inspections (prioritas safety & resolve), 20+ quick-fix intentions (Expand `*`, DML Preview, CTE extract/inline, alias/quote/qualify), live templates, formatter | Phase 4 |
| **Explain Plan / Explain Analyze Visualizer** | `rudmes-driver::ExplainProvider` + `rudmes-ui::explain` (Tree table + Flame/Node graph + Raw JSON/Text untuk PG/MySQL/SQLite/MSSQL/DuckDB) | Phase 4 |
| **Data Grid (`intellij.grid`, 150 actions)** | `rudmes-grid` + `rudmes-ui::grid` — 120 FPS virtualized grid, paging, `WHERE`/`ORDER BY` bar, local filter/sort, Transpose, Record View, Tree Table (JSON/Mongo), Pin/Hide columns, Column Stats & Heatmap, Compare Cells | Phase 3 |
| **Inline Data Editing + Staged DML Preview** | `rudmes-grid::mutating` — staged edits, Add/Clone/Delete rows, Set NULL/Default/UUID/NOW/SQL Expr, Live DML Preview, Submit/Commit/Rollback, Value Editor (Text/JSON/XML/Hex/Image/LOB load-save), FK Jump (`GotoReferenced` / `GotoReferencing`) | Phase 3 |
| **14+ Extractors & 10 Aggregators** | `rudmes-io` — CSV, TSV, JSON, XML, HTML, Markdown, Pretty ASCII, SQL Insert (single/multi-row), SQL Update, WHERE clause, One-Row, Python DataFrame, XLSX + 10 live status-bar aggregators + custom Rhai/Lua scripts | Phase 5, 7 |
| **Data Import & Copy Table & Native Dump/Restore** | `rudmes-io` — Import wizard (CSV/TSV/JSON/XLSX) dengan type inference & column mapping, cross-datasource Copy Table, wrapper UI `pg_dump`/`mysqldump`/`sqlite3`/`mongodump` | Phase 5 |
| **Visual Schema Editor, DDL Gen & Schema Diff** | `rudmes-ui::schema_editor` + `rudmes-introspect::diff` — Modify Table/Index/FK/Constraint dengan live DDL preview, 2-way Schema Diff & Migration SQL generator, Table Data Content Diff | Phase 5 |
| **Interactive ERD / UML Diagrams (40 actions)** | `rudmes-diagram` + GPUI Canvas — zoom/pan ERD, physical + virtual FKs, cycle/path/neighborhood highlight, export Mermaid / DOT / PlantUML / GraphML / SVG | Phase 6 |
| **Charts & Geo Viewer** | Native GPUI Charts (Bar/Line/Area/Scatter/Pie, PNG/SVG export) + Native vector Geo/WKT/GeoJSON viewer (`wkt` + `geo`, **tanpa Chromium/JCEF!**) | Phase 6 |
| **Full-Text DB Search & Cross-DB Queries** | Parallel batched `DatabaseView.FullTextSearch` + **Cross-DataSource SQL Joins bertenaga embedded DuckDB**! | Phase 6 |
| **Built-in MCP Server (`DatabaseToolset`)** | `rudmes-mcp` (`rmcp`) — **opt-in**, 0 MB overhead saat tidak dinyalakan | Phase 7 |
| **GitHub Copilot Plugin & AI Inline Completion** | `rudmes-ai` — **opt-in & lazy-loaded**: GitHub Copilot via `copilot-language-server` (LSP ghost-text + idle auto-shutdown) + BYOK FIM/SQL Assistant (OpenAI/Anthropic/Gemini/Ollama, schema-only context, 0 subprocess) | Phase 4 |
| **Sengaja Dibuang (Bloat DataGrip)** | ❌ JVM/JBR, ❌ JCEF Chromium (336 MB), ❌ Bundled `air-plugin` (356 MB) & `fullLine` local ML (307 MB) always-on, ❌ `grazie` NLP (73 MB), ❌ `bigdatatools` (188 MB), ❌ `remdev`/Fleet RPC, ❌ Compose/Swing double stack | **Eliminates >2.8 GB disk & >1 GB idle RAM!** |

---

## 6. Phased Implementation Roadmap (Phase 0 – Phase 7)

| Fase | Nama Milestone | Fokus Utama | Exit Gate (Verifiable) |
| :--- | :--- | :--- | :--- |
| **Phase 0** | **Foundation & GPUI Shell** | Workspace Cargo, GPUI 0.3 + `gpui-component 1.1` dock shell, Tokio bridge, RSS telemetry HUD, CI & memory benchmark harness | Warm first-frame < 250 ms (< 200 ms w/ precompiled Metal), Rust heap < 35 MB / `phys_footprint` < 75 MB (Retina 2×), 0 warnings |
| **Phase 1** | **Core Connectivity, Introspection & Explorer** | Keychain crypto, SSH tunneling (`russh`), Tier-1 drivers (PostgreSQL, MySQL/MariaDB, SQLite), 3-level disk-cached introspection, Database Explorer tree, Connection Dialog & Color Guards | Connect PG/MySQL/SQLite via direct & SSH, browse 5,000+ tables dengan idle RSS < 60 MB |
| **Phase 2** | **SQL Query Console & Execution Engine** | Multi-tab Rope SQL editor, Tree-sitter highlight/folding, smart statement splitting, parameterized queries, streaming execution + server-side Cancel, Auto/Manual Tx, Query History FTS5, Services/Output log | Execute multi-statement & cancel heavy queries tanpa UI freeze; history search < 5 ms |
| **Phase 3** | **120 FPS Data Grid, Inline Editing & Viewers** | `ChunkedColumnStore`, virtualized GPUI grid, paging, `WHERE`/`ORDER BY` bar, local filter/sort, Transpose & Record view, staged inline edit + DML preview + Commit/Rollback, Rich Value Editor (JSON/Hex/Image/LOB), FK navigation, Column stats & heatmap | Scroll 100k rows × 20 cols di 120 FPS dengan RSS < 140 MB; tutup tab → RAM turun >85% |
| **Phase 4** | **SQL Intelligence, Inspections, AI/Copilot & Explain Plan** | Schema-aware autocomplete + FK JOIN completion, 25+ safety & semantic inspections (`SqlWithoutWhere`, resolve, types, group by), 20+ quick-fix intentions (Expand `*`, DML Preview as SELECT, CTE extract/inline), SQL Formatter, Live Templates, Explain Plan Visualizer, plus **opt-in lazy GitHub Copilot (LSP) & BYOK AI ghost-text completion (`rudmes-ai`)** | Deteksi `DELETE`/`UPDATE` tanpa `WHERE` real-time; autocomplete < 10 ms dari disk cache; Copilot auto-shutdown saat idle |
| **Phase 5** | **Extractors, Import/Export, Schema Editor & Diff** | 14+ Extractors & 10 Aggregators, CSV/JSON/XLSX Import Wizard, Cross-DB Copy Table, Visual Modify Table/Object + live DDL preview, Schema Diff & Migration generator, Table Data Content Diff, Native `pg_dump`/`mysqldump` runner | Round-trip import/export 100k rows XLSX/CSV/SQL; generate valid migration SQL diff |
| **Phase 6** | **Tier-2 Engines, ERD, Charts, Geo & Full-Text Search** | DuckDB (+ local Parquet/CSV/JSON & Cross-DB joins), MS SQL Server (`tiberius`), MongoDB (+ Tree Table View), Redis Key Browser, ClickHouse, Interactive ERD Canvas (Mermaid/DOT/PlantUML/SVG), GPUI Charts, Native WKT/Geo Viewer, Full-Text DB Search | Semua 8 engine aktif & teruji via integration test containers; ERD 100 tabel smooth 120 FPS |
| **Phase 7** | **Power Features, Migration, MCP & Release** | Notebook Mode, Custom Rhai/Lua Extractors, DataGrip `dataSources.xml` one-click importer, Opt-in MCP Server (`rmcp`), Full DataGrip macOS Keymap, macOS `.app` bundle & signing/notarization, Final RAM & Performance Certification | Pass seluruh Hard Engineering Budgets di Bagian 1.1; release binary < 45 MB |

---

## 7. Strategi Pengujian, Security & Quality Gates

Seluruh standar detail untuk **Security, Rust Best Practices, Performance, UI/UX Smoothness, dan Reliability** tercatat di **[04 — Quality Standards](04-quality-security-ux-reliability.md)** dan wajib lulus di setiap fase:

1. **Static & Security Gates:** `#![forbid(unsafe_code)]` di seluruh crate library, `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` pada non-test code, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo audit`, dan `cargo deny check`.
2. **Unit, Contract & Property Tests:** Setiap crate core bebas GPUI diuji cepat dengan `cargo test`; semua driver wajib lulus shared driver conformance suite + tes `quote_ident` anti SQL-injection.
3. **Driver Integration & Chaos Tests:** Docker Compose test matrix lokal (PostgreSQL, MySQL, MariaDB, MSSQL, MongoDB, Redis, ClickHouse) + simulasi network/SSH drop (verifikasi transaction-safe state machine tidak auto-reconnect diam-diam di tengah manual transaction).
4. **Memory, Soak & Fuzz Regression CI Gate:**
   - `ChunkedColumnStore` 100k baris × 20 kolom < 40 MB alokasi heap; idle `rudmes` < 45 MB Rust heap / < 75 MB `phys_footprint` (macOS arm64 Retina 2×); drop tab mereklamasi > 85% RAM.
   - Soak test (100 buka-tutup tab + 1.000 query) → 0 memory leak & 0 zombie SSH tunnel.
   - Fuzz test (`cargo-fuzz`) pada SQL splitter, URL/JDBC parser, WKT parser, dan CSV/JSON importer.
5. **DataGrip Parity Checklist:** Setiap fitur di `docs/03-rudmes-todo-tasks.md` dipetakan langsung ke taksonomi referensi fitur di `docs/01-datagrip-feature-reference.md`.
