# rudmes — Native DBMS with Rust + GPUI

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![CI](https://github.com/kevadamar/rudmes/actions/workflows/ci.yml/badge.svg)](https://github.com/kevadamar/rudmes/actions/workflows/ci.yml)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-orange.svg)](rust-toolchain.toml)

> **rudmes** (*Rust Database Management System*) is a native desktop database client built with **Rust + GPUI**, using **JetBrains DataGrip** as a conceptual feature and UX reference while delivering ultra-low idle memory, fast startup, and GPU-accelerated rendering without a JVM or embedded Chromium.

*[Baca dalam Bahasa Indonesia →](README.id.md)*

---

## Why `rudmes`?

Measured on macOS Apple Silicon (`arm64`, Retina 2×) against release build `target/release/rudmes`:

| Metric | Typical JVM Database IDE | `rudmes` (Measured) |
| :--- | :--- | :--- |
| **Binary Size** | Hundreds of MB to > 1 GB | **`44.94 MiB`** single native binary (default features) |
| **Runtime & UI** | JVM + Swing/Java2D + embedded Chromium | Native Rust + **GPUI 0.3.0** + `mimalloc 3.7.3` |
| **Warm First Frame** | Several seconds | **`~223 ms`** (warm; `< 250 ms` gate) |
| **Catalog Footprint (10 DS + 5k tables)** | High heap overhead | **`7.25 MB` RSS** (`0.50 ms` FTS5 lookup) |
| **100k × 20 Grid (headless)** | Hundreds of MB boxed objects | **`15.10 MB`** columnar store / **`24.28 MB`** active RSS |
| **Memory Reclamation on Drop** | Conservative GC shrinking | **`100.0%`** OS RSS reclaimed (`phys_footprint` `22 MB` → `5.0 MB`) |
| **GUI Idle RSS (incl. Retina framebuffer)** | ~1–2+ GB RSS | **`~93–104 MB`** (includes `~36 MB` Retina `IOSurface`) |

---

## Key Features

- **Connectivity & Security:** Tier-1 drivers (**SQLite**, **PostgreSQL**, **MySQL/MariaDB**) compiled in by default; optional feature-gated Tier-2/3 engines (**DuckDB**, **SQL Server / Azure SQL**, **MongoDB**, **Redis**, **ClickHouse**, plus **Cassandra**, **Oracle**, **BigQuery**, **Snowflake**, **Trino** seams). OS Keychain (`keyring` + `zeroize`), TLS (`rustls`), SSH tunneling (`russh` with `known_hosts` TOFU verification), Read-Only guard, and environment color badges.
- **3-Level Introspection & Explorer:** Disk-backed SQLite WAL + FTS5 catalog cache, fragment refresh, virtual foreign keys, `Cmd+O` fuzzy object jump, Quick Documentation, and 2-way Editor ↔ Explorer sync.
- **SQL Console & Intelligence:** Rope editor with Tree-sitter highlighting, dialect-aware statement splitter, parameterized queries, streaming multi-result execution (`mpsc::channel(16)`), FTS5 query history & audit log, 26 SQL inspections (`SqlWithoutWhere`, read-only side effects, resolve, etc.), quick-fix intentions (`PreviewDmlAsSelect`, `ExpandColumnList`), formatter, 14 live templates, Explain Plan visualizer, and **SQL Notebook Mode**.
- **Virtualized Data Grid & Viewers:** `ChunkedColumnStore` (4,096-row chunks, null bitmaps, lazy LOB > 4 KiB), server-side & local filters/sort, transpose/record views, inline transactional editing with Undo/Redo & DML preview, FK navigation, statistics/heatmap, binary/hex/image LOB viewer (`Load File` / `Save LOB`), and table content diff.
- **Schema Tools & I/O:** 14+ streaming extractors (`CSV`, `TSV`, `JSON`/`JSONL`, `XML`, `HTML`, `Markdown`, `SQL`, `XLSX`, etc.), sandboxed custom scriptable extractors/aggregators, 3-step **Import Data Wizard** (`CSV`/`TSV`/`JSON`/`JSONL`/`Excel`), cross-DB copy table planner, visual Modify Table / Grants, Schema Diff & migration generator, Database Changes staging panel, shell-free CLI dump/restore wrapper, and DataGrip `dataSources.xml` importer.
- **Diagrams, Charts, Geo, AI & MCP:** Sugiyama ERD canvas + Mermaid/DOT/PlantUML/GraphML/SVG export, native charts, WKT vector geo viewer, **opt-in `rudmes-ai`** (ghost-text completion, `Cmd+I` BYOK prompt, GitHub Copilot LSP client with schema-only guard), and **opt-in `rudmes-mcp`** (`stdio`, read-only, allowlist).
- **Accessibility & Craft:** 6 WCAG AA-verified theme presets (`Light`, `Dark`, `Solarized Light`, `Solarized Dark`, `Darcula`, `High Contrast`), tabular numerals, `Reduce Motion` respect, crash-safe continuous draft persistence, and transaction-safe disconnect handling (never silently reconnects mid-manual-transaction).

---

## Quick Start

### Prerequisites

- **Rust `1.97+`** (see `rust-toolchain.toml`)
- **macOS (Apple Silicon):** Xcode Command Line Tools (default `runtime_shaders` avoids needing the optional MetalToolchain)
- **Linux:** see [CONTRIBUTING.md](CONTRIBUTING.md) for GUI/XKB/Wayland system packages

### Build & Run

```bash
git clone https://github.com/kevadamar/rudmes.git
cd rudmes

# Release build (default: SQLite, PostgreSQL, MySQL/MariaDB)
cargo build --release
./target/release/rudmes

# Or open a file directly
./target/release/rudmes path/to/mydb.sqlite

# Optional macOS .app bundle
./scripts/package_macos_app.sh
```

### Optional Features

Keep the default binary under `< 45 MiB` by enabling Tier-2/3 drivers or AI only when needed:

```bash
cargo build --release -p rudmes-app --features tier2-redis,tier2-mssql,tier2-mongo,tier2-clickhouse,tier3-all,ai
cargo test -p rudmes-driver-duckdb --features native-duckdb
```

### Verification

- **Unit & fuzz-corpus tests:** `cargo test --workspace` (**101 passed, 0 failed, 6 ignored**)
- **Live DB integration matrix (`8/8` verified):** SQLite3, PostgreSQL 16, MySQL 8.4.0, Redis 6.2, DuckDB native, MongoDB 7, ClickHouse 24, SQL Server / Azure SQL Edge (`arm64`)
- **Fuzzing (`cargo-fuzz` + ASan):** **261,547 runs, 0 crashes** across SQL splitter, URL parser, CSV importer, and WKT parser
- **Platform support:** Verified live on **macOS Apple Silicon (`arm64`)**. Cross-platform CI (`ubuntu-latest`, `windows-latest`, `macos-latest`) is configured in [.github/workflows/ci.yml](.github/workflows/ci.yml).

---

## Documentation

Most detailed engineering documents are currently written in Indonesian:

1. [01 — DataGrip Feature Reference](docs/01-datagrip-feature-reference.md)
2. [02 — Architecture & Implementation Plan](docs/02-rudmes-architecture-plan.md)
3. [03 — Master Todo & Verification Checklist](docs/03-rudmes-todo-tasks.md)
4. [04 — Quality, Security, UX & Reliability Standards](docs/04-quality-security-ux-reliability.md)
5. [05 — User Guide, Shortcuts & Migration](docs/05-user-guide.md)

Also see [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), [NOTICE](NOTICE), and [LICENSE](LICENSE).

---

## License & Disclaimer

Licensed under the **Apache License 2.0** — see [LICENSE](LICENSE) and [NOTICE](NOTICE).

**rudmes** is an independent open-source project. *JetBrains* and *DataGrip* are trademarks of JetBrains s.r.o. `rudmes` is not affiliated with, endorsed by, or derived from JetBrains source code or proprietary assets.
