# rudmes — DBMS with Rust + GPUI

> **rudmes** (*Rust Database Management System*) adalah aplikasi desktop database client native berbasis **Rust + GPUI** yang dirancang untuk menghadirkan workflow setara IDE database modern (dengan **JetBrains DataGrip** sebagai referensi fitur & ergonomika) dengan konsumsi memori idle rendah, startup instan, dan rendering GPU native (Metal / DirectX / Vulkan).

---

## Mengapa `rudmes` Dibuat?

IDE database berbasis JVM dan browser embedded umumnya membawa overhead memori besar saat idle. `rudmes` dibangun dari nol dalam Rust agar tetap ringan, cepat, dan fokus 100% pada produktivitas database:

| Metrik | IDE Database Berbasis JVM (Tipikal) | Target `rudmes` (Rust + GPUI) |
| :--- | :--- | :--- |
| **Ukuran App Bundle** | Ratusan MB hingga > 1 GB (JVM + plugin + browser) | **< 45 MiB** single native binary |
| **Runtime & Rendering** | JVM + Swing/Java2D + Chromium embedded untuk web/geo views | Native compiled Rust + **GPUI 0.3.0** (GPU native, tanpa JVM/Chromium; autocomplete SQL native + opt-in AI/Copilot) |
| **RAM Idle** | ~1–2+ GB RSS (heap + GC + index + subprocess JDBC) | **< 60 MB** (10 DS + 5k tabel ter-cache), **~100 MB** termasuk framebuffer Retina GPU |
| **Startup Time** | Beberapa detik | **< 250 ms** (warm first-frame) |
| **Grid & Editor** | Toolkit desktop tradisional | **120 FPS** GPU-accelerated virtualized grid & rope editor |

---

## Dokumen Proyek

1. **[01 — DataGrip Feature Reference (`rudmes` Parity Guide)](docs/01-datagrip-feature-reference.md)**
   - Ringkasan taksonomi fitur dan ergonomika workflow database yang dijadikan referensi desain (`connectivity`, introspeksi 3-level, SQL intelligence/inspections/intentions, data grid, extractors & aggregators, schema editor/diff, import/export/dump, ERD, charts, geo viewer, dan MCP).
2. **[02 — Architecture & Implementation Plan (`rudmes`)](docs/02-rudmes-architecture-plan.md)**
   - Desain modular berbasis **Rust 1.97+**, **`gpui 0.3.0`**, **`gpui-component 1.1.0`**, **`tokio`**, **`sqlparser`**, **`tree-sitter-sequel`**, dan driver native Rust (`tokio-postgres`, `mysql_async`, `rusqlite`, `duckdb`, `tiberius`, `mongodb`, `redis`, `reqwest` ClickHouse, `russh`).
   - Topologi Cargo workspace modular dengan deep-module boundaries, termasuk `rudmes-ai` opt-in/lazy untuk GitHub Copilot & BYOK AI.
   - Strategi memori rendah (`ChunkedColumnStore`, disk-backed SQLite WAL catalog cache, lazy connections, `mimalloc` eager decommit).
3. **[03 — Master Todo & Task Breakdown (`rudmes`)](docs/03-rudmes-todo-tasks.md)**
   - Checklist eksekusi per fase (`P0`–`P7`) dengan status, target crate, acceptance criteria, serta hasil verifikasi memory/performance/security gates.
4. **[04 — Quality Standards: Security, Best Practices, Performance, UI/UX & Reliability](docs/04-quality-security-ux-reliability.md)**
   - Standar security (`keyring`, `zeroize`, SSH `known_hosts`, SQL/CLI injection prevention, secret redaction, `#![forbid(unsafe_code)]`), Rust best practices, performance backpressure, aksesibilitas WCAG AA, serta reliability.
5. **[05 — User Guide](docs/05-user-guide.md)**
   - Panduan penggunaan, shortcut keyboard macOS, dan migrasi konfigurasi dari DataGrip ke `rudmes`.

---

## Catatan Desain

`rudmes` adalah proyek independen open-source yang diimplementasikan dari nol dalam Rust. **JetBrains DataGrip** digunakan semata-mata sebagai referensi konseptual untuk cakupan fitur dan ergonomika workflow database — tidak ada kode sumber, aset visual, maupun mekanisme proprietary milik JetBrains yang digunakan atau disertakan.
