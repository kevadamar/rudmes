# 04 — Quality Standards: Security, Best Practices, Performance, UI/UX & Reliability

Dokumen ini menetapkan **standar rekayasa wajib (non-negotiable quality gates)** untuk pengembangan **`rudmes`** agar aplikasi tidak hanya memiliki paritas fitur DataGrip, tetapi juga **aman untuk database produksi, idiomatik Rust, ultra-responsif, ramah digunakan, dan tahan banting (reliable)**.

---

## 1. Security Standards (Production-Grade Database Safety)

Aplikasi DBMS memegang akses langsung ke database produksi dan kredensial sensitif; setiap celah keamanan berdampak fatal.

### 1.1 Secrets, Credentials & Memory Hygiene
- **Zero Plaintext Secrets on Disk:** Password DB, SSH private key passphrase, dan token GitHub Copilot / BYOK AI **hanya** disimpan di OS Keychain via `keyring 4.2` (macOS Keychain Services / Secret Service / Windows Credential Manager). File workspace (`.rudmes/datasources.toml`) hanya menyimpan `secret_key_id`.
- **Memory Zeroization (`zeroize 1.9.2`):** Seluruh struct pembawa secret (`SecretString`, password buffer, API token, key bytes) wajib membungkus `Zeroizing<String>` / `#[derive(Zeroize, ZeroizeOnDrop)]` agar memori segera dihapus begitu handshake selesai.
- **Zero Credential Leakage in Logs & Crash Dumps:** Middleware redaction wajib menyaring password, bearer token, query parameter sensitif, dan connection URL (`user:pass@host`) sebelum ditulis ke `tracing` log, SQL Audit Log, maupun local crash report.
- **Strict Local Storage Permissions:** Direktori `~/.local/share/rudmes/` (`state.db`, `catalog.db`, log, history) dibuat dengan permission **`0700`** (direktori) dan **`0600`** (file, owner-only). Tersedia opsi **"Disable Query Literal History"** per Data Source (disarankan aktif untuk environment Production).

### 1.2 Network, Transport & Authentication Security
- **Strict TLS/SSL (`rustls 0.23`):** Default TLS mode `prefer`/`require` dengan dukungan `verify-ca`, `verify-full`, custom CA PEM, dan mTLS client certificate. Tidak pernah men-disable verifikasi sertifikat secara diam-diam tanpa peringatan eksplisit di UI.
- **SSH Host Key Verification (Anti-MITM):** `rudmes-ssh` (`russh`) **DILARANG** memakai `accept_all_server_keys`. Wajib memverifikasi host key terhadap `~/.ssh/known_hosts`:
  - Host baru → tampilkan modal **TOFU Fingerprint Confirmation** (SHA-256) sebelum menyimpan ke `known_hosts`.
  - Host key berubah → **blokir koneksi** dengan peringatan MITM keras!

### 1.3 Query, Injection & Sandbox Hardening
- **Internal SQL Injection Prevention:** Seluruh SQL yang dihasilkan oleh engine internal (Introspector, DML Inline Grid Editor, Schema Editor, Filter/Order Builder, Data Importer, Copy Table) **wajib**:
  - Menggunakan **parameterized query** (`$1`, `?`, `@p1`) untuk seluruh nilai sel/literal.
  - Menggunakan **dialect-aware strict identifier quoting** (`quote_ident()` yang melakukan escape delimiter dengan benar: `""` untuk Postgres/SQLite/Oracle, `` `` `` untuk MySQL, `[]` untuk MSSQL) — tidak pernah string-interpolation mentah!
- **CLI Dump/Restore Anti Command-Injection:** Wrapper `pg_dump`/`mysqldump`/`sqlite3` **DILARANG** memanggil shell (`sh -c`). Wajib menggunakan `std::process::Command::new(bin).args(&[...])` secara eksplisit. Kredensial dikirim lewat child env (`PGPASSWORD`/`MYSQL_PWD`) atau file temporary `.pgpass` ber-permission `0600` yang langsung dihapus otomatis via RAII drop — **tidak pernah lewat CLI arguments** (yang terbaca di `ps aux`).
- **Production Destructive Guardrails:**
  - Read-Only connection menolak query mutating di sisi klien + mengaktifkan session read-only di server bila didukung.
  - `DELETE`/`UPDATE` tanpa `WHERE`, `DROP`, atau `TRUNCATE` memunculkan konfirmasi eksplisit dengan tombol 1-klik **"Preview as SELECT"** + environment color banner merah untuk Production.
- **Scriptable Extractor Sandbox:** Custom extractor (Rhai/Lua) berjalan dengan batas ketat **max operations/CPU steps**, **max memory**, dan **0 akses filesystem / network / process execution**.
- **AI / Copilot Privacy Boundary (`rudmes-ai`):** Secara default **schema-only** (hanya mengirim DDL ringkas tabel relevan pada query aktif). Pengiriman isi baris data (row data) **diblokir secara default** kecuali user memberi persetujuan eksplisit per aksi.
- **MCP Server Hardening (`rudmes-mcp`):** Mati secara default (`off`), bind hanya `stdio` atau `127.0.0.1`, default mode **Read-Only**, explicit allowlist Data Source yang boleh diakses AI agent, hard row limit, dan audit log setiap tool call.
- **Supply Chain & Memory Safety:**
  - `#![forbid(unsafe_code)]` pada seluruh crate library (`rudmes-core`, `rudmes-sql`, `rudmes-grid`, `rudmes-io`, `rudmes-driver-*`, `rudmes-ssh`, `rudmes-crypto`, `rudmes-ai`, `rudmes-mcp`, `rudmes-ui`). Satu-satunya `unsafe` yang diizinkan adalah modul kecil terisolasi di `rudmes-app` untuk FFI macOS (`mach_task_basic_info` & `malloc_zone_pressure_relief`) dengan komentar `// SAFETY:` lengkap.
  - Wajib lulus `cargo audit` & `cargo deny check` di CI.

---

## 2. Rust & Architecture Best Practices

- **Deep Modules & Headless Core:** Seluruh logic domain (`rudmes-core`, `rudmes-sql`, `rudmes-grid`, `rudmes-io`, `rudmes-introspect`, `rudmes-diagram`, `rudmes-driver-*`) 100% bebas dependensi GPUI sehingga cepat dikompilasi dan diuji headless lewat `cargo test`.
- **Zero-Panic Production Policy:** Workspace lint wajib menegakkan:
  - `#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]` pada kode non-test (`#[cfg(not(test))]`).
  - `cargo clippy --workspace --all-targets -- -D warnings` dan `cargo fmt --all -- --check` wajib hijau di setiap commit/fase.
- **Structured Error Handling:**
  - Library crates memakai `thiserror 2.0.24` dengan enum error terstruktur (kode error, konteks, dan saran pemulihan/remediation yang ramah user).
  - `anyhow 1.0.105` hanya dipakai di entrypoint biner `rudmes-app`.
- **GPUI Ownership & Anti-Leak Discipline:**
  - Setiap callback async GPUI wajib memegang `WeakEntity<T>` (bukan strong handle permanen) agar tab yang ditutup segera ter-drop dan tidak menimbulkan reference cycle / memory leak.
  - State mengikuti aliran unidireksional (Action → Model Update → `cx.notify()`).
- **Observability (`tracing 0.1.45` + `tracing-appender 0.2.6`):**
  - Structured spans untuk setiap lifecycle koneksi, eksekusi query, introspeksi, dan render frame lambat (> 16 ms), ditulis ke rotating log file lokal dengan redaction secret aktif.
- **Shared Driver Conformance Test Suite:**
  - Setiap crate `rudmes-driver-*` wajib lulus contract test suite yang sama (UTF-8/emoji/NULL/numeric precision/binary round-trip, streaming chunking, cancel query, commit/rollback, dan akurasi introspeksi).

---

## 3. Performance Standards (Zero-Jank & Ultra-Low Idle RAM)

| Metrik | Target Hard Gate | Mekanisme Enforcement |
| :--- | :--- | :--- |
| **Cold Startup → First Frame** | **< 250 ms** (target < 200 ms w/ precompiled Metal) | Lazy init grammar/tema/icon, hanya hydrate tab aktif saat boot, tab background di-hydrate saat diklik |
| **Idle RAM (0 koneksi)** | **< 45 MB Rust heap / < 75 MB `phys_footprint`** (Phase 0: heap < 35 MB, Retina 2× `IOSurface` ~36 MB) | Native Rust + GPUI, 0 JVM/Chromium/ML idle, event-driven redraw |
| **Idle RAM (10 DS + 5k cached tables)** | **< 60 MB RSS** | Disk-backed catalog cache SQLite WAL + FTS5, LRU cache kecil (< 2 MB) untuk schema autocomplete |
| **Active RAM (3 conn + 100k×20 grid)** | **< 140 MB RSS** | `ChunkedColumnStore` (typed buffers + `BitVec` + `StringArena` + lazy LOB > 4 KiB) |
| **Memory Reclamation on Tab Close** | **> 85% kembali ke OS < 5 detik** | Deterministic RAII drop + macOS `malloc_zone_pressure_relief` saat drop > 16 MB |
| **Foreground UI Event Budget** | **< 4 ms / event (120 FPS = 8.3 ms)** | **0 blocking I/O di main thread!** Semua SQL parsing (`sqlparser`), diffing, formatting, local sort/filter > 10k rows, export/import, & SQLite reads berjalan di background executor |
| **Backpressure & Anti-OOM Guard** | **Bounded `mpsc::channel(16)`** | Streaming cursor dengan configurable max in-memory cap (default mis. 100k rows/tab + paging) agar `SELECT *` pada tabel 100 juta baris tidak membuat OOM |
| **Virtualization Everywhere** | **O(visible rows) render cost** | Virtualized grid (vertical + horizontal), virtualized Database Explorer tree (50k tabel tetap 120 FPS), virtualized Query History list |
| **Debounced Stale Cancellation** | **150–250 ms debounce** | Mengetik cepat otomatis membatalkan task inspection/autocomplete/Copilot generasi lama (`request_generation_id`) |

---

## 4. UI/UX Friendly, Smooth & Accessible Standards

`rudmes` harus terasa **native macOS, tenang, cepat, intuitif bagi pemula, sekaligus tajam bagi power-user DataGrip**:

- **Visual Craft & Anti-Slop Hierarchy:**
  - Tipografi tajam: UI pakai system font macOS (SF Pro), SQL Editor & Data Grid pakai monospace dengan **tabular numerals (`tnum`)** agar angka/ID/timestamp sejajar vertikal sempurna!
  - Tema Light & Dark terkalibrasi dengan kontras teks **WCAG AA (>= 4.5:1)**, pembedaan visual jelas untuk `NULL` (italic muted badge), tipe angka (rata kanan), boolean (checkbox/pill), dan dirty cell (indikator warna halus).
  - Clean layout tanpa tumpukan card-dalam-card; density nyaman dengan opsi *Compact / Comfortable* untuk pengguna layar laptop maupun monitor ultrawide.
- **Smooth 120 FPS Ergonomics:**
  - Optimistic instant feedback (< 16 ms) pada setiap klik, seleksi, dan shortcut.
  - Pixel-precise horizontal & vertical trackpad inertia scrolling di Data Grid & ERD Canvas.
  - Live query telemetry inline: spinner halus + elapsed timer (`0.38s • 12,450 rows`) + tombol Cancel 1-klik — tidak pernah membekukan editor atau tab lain!
  - Menghormati preferensi macOS **Reduce Motion**.
- **Keyboard-First + Beginner-Friendly Discoverability:**
  - Full DataGrip macOS keymap (`Cmd+Enter`, `Cmd+O`, `Cmd+Shift+A`, `Cmd+F12`, `Cmd+K`, `Cmd+Alt+L`, `Alt+Enter`, `Esc`) + setiap tombol toolbar menampilkan tooltip nama aksi & shortcut-nya.
  - **Zero-Friction Onboarding & Empty States:** Saat workspace kosong, tampilkan aksi 1-klik yang jelas: *New Connection*, *Import from DataGrip*, *Open SQLite/DuckDB/CSV File*, atau *Try Sample Database*.
- **Actionable Error UX:**
  - Error SQL dari server diparsing posisi baris/kolomnya untuk memberi underline tepat di editor + kartu error ringkas berisi penyebab & aksi 1-klik (*Jump to Line*, *Reconnect*, *Open SSH Settings*, *Preview as SELECT*).
- **Zero Data-Loss Editing UX:**
  - Full Undo/Redo di SQL Editor **dan** di staged inline Data Grid edits.
  - Konfirmasi jelas saat menutup tab dirty atau keluar aplikasi jika masih ada perubahan grid/transaksi uncommitted.

---

## 5. Reliability & Resilience Standards

- **Crash-Safe Continuous Draft Recovery:** Buffer tab SQL console & scratch query otomatis tersimpan (debounced setiap 2 detik) ke SQLite WAL (`state.db`). Force-quit, crash, atau mati listrik tidak menghilangkan satu karakter pun pekerjaan user.
- **Connection & Transaction State Machine (ANTI-CORRUPTION RULE):**
  - State eksplisit: `Disconnected → Connecting → Ready → Executing → InTransaction → Reconnecting → Broken`.
  - Jika koneksi TCP/SSH putus saat **idle (`Ready`)** → otomatis reconnect transparan pada query berikutnya.
  - **ATURAN KRITIS:** Jika koneksi putus saat berada di dalam **Manual Transaction (`InTransaction`)**, `rudmes` **DILARANG** auto-reconnect diam-diam dan melanjutkan statement berikutnya di sesi baru! Wajib transisi ke `Broken`, memberi notifikasi eksplisit *"Connection lost — transaction was rolled back by server"*, dan meminta konfirmasi user sebelum eksekusi lanjutan.
- **Session Fault Isolation:** Setiap sesi/tab DB berjalan terisolasi; error protokol, timeout, atau panic driver (ditangkap lewat Tokio `JoinError`) hanya menandai tab tersebut dengan tombol *"Reconnect / Reset Session"* — tidak pernah menjatuhkan seluruh aplikasi atau menghilangkan tab lain.
- **Graceful Shutdown Protocol (`Cmd+Q`):**
  - Mengecek apakah ada query berjalan atau transaksi manual belum di-commit → prompt (*Commit / Rollback / Cancel Exit*).
  - Mengirim sinyal `CANCEL`/`ROLLBACK`, menutup semua SSH tunnel & child process cleanly (0 zombie socket/proses tersisa), serta flush SQLite WAL sebelum exit.
- **Atomic File Writes & Safe Schema Migrations:**
  - Semua penulisan file konfigurasi/export memakai pola **write-temp → `fsync` → atomic rename**.
  - Migrasi skema `state.db` & `catalog.db` memakai versi terurut dengan auto-backup (`*.bak`) sebelum migrasi dijalankan.
- **Soak, Chaos & Fuzz Verification:**
  - **Fuzz targets (`cargo-fuzz`):** SQL statement splitter, connection URL/JDBC parser, WKT parser, dan CSV/JSON importer.
  - **Soak test:** Buka-tutup 100 tab + jalankan 1.000 query + simulasi putus jaringan/SSH → wajib **0 memory leak**, **0 zombie SSH tunnel**, dan **0 crash**.
