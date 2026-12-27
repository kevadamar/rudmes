# `rudmes` — User Guide, Shortcuts & DataGrip Migration (`P7-12`)

**`rudmes`** adalah native desktop DBMS berbasis **Rust + GPUI** dengan konsumsi memori idle ultra-rendah (~19 MB Rust heap, ~206–220 ms warm start ke frame pertama), penyimpanan katalog disk-backed (SQLite WAL + FTS5), serta prinsip keamanan zero-plaintext-secret.

---

## 1. Memulai Cepat (Quick Start)

1. **Try Demo DB:** Klik tombol **Try Demo DB** pada halaman Welcome untuk membuat dan mengintrospeksi database contoh `demo.sqlite`.
2. **Koneksi Baru (`Cmd+N`):** Tambah PostgreSQL, MySQL/MariaDB, atau SQLite melalui form atau paste URL/JDBC string (`postgres://`, `mysql://`, `sqlite://`, `jdbc:...`). Password disimpan eksklusif di **macOS Keychain**.
3. **Buka File Langsung via CLI:**
   ```bash
   rudmes mydb.sqlite
   rudmes data.csv
   rudmes query.sql
   ```
4. **SSH Bastion & TLS:** Verifikasi `~/.ssh/known_hosts` selalu aktif (TOFU fingerprint modal untuk host baru, hard block untuk key mismatch/MITM).

---

## 2. Cheatsheet Shortcut Keyboard (macOS DataGrip Preset)

| Aksi | Shortcut |
| :--- | :--- |
| Command Palette | `Cmd+Shift+A` |
| New Connection | `Cmd+N` (via menu/toolbar) |
| New SQL Console | `Cmd+T` |
| Go to Database Object (FTS5) | `Cmd+O` |
| Quick Documentation | `Ctrl+J` |
| Execute Statement / Selection | `Cmd+Enter` |
| Execute Entire Script | `Cmd+Shift+Enter` |
| Cancel Active Query | `Cmd+F2` |
| Format SQL | `Cmd+Alt+L` |
| Query History (FTS5 + Audit + Bookmarks) | `Cmd+Alt+E` |
| Bookmark SQL Line | `Cmd+F3` |
| Columns List (Pin / Hide / Auto-Fit) | `Cmd+F12` |
| Foreign Key Navigation | `Cmd+B` |
| Toggle Database Explorer / Bottom / Inspector | Toolbar / Status Bar |

---

## 3. Migrasi dari JetBrains DataGrip → `rudmes`

1. Di DataGrip, temukan file non-secret `dataSources.xml` di direktori project (`.idea/dataSources.xml`).
2. Di `rudmes`, klik **Import from DataGrip** pada halaman Welcome atau Command Palette (`Cmd+Shift+A`).
3. Masukkan path `dataSources.xml`. `rudmes` akan mengimpor nama koneksi, host/port/database, JDBC URL, status Read-Only, dan warna environment (Production/Staging/Dev) **tanpa membaca password**.
4. Buka dialog koneksi masing-masing untuk memasukkan password sekali saja ke **macOS Keychain**.

---

## 4. Keamanan & Privasi

- **Zero Plaintext Secrets:** Password DB/SSH dan token disimpan di macOS Keychain (`keyring`) + `zeroize` di RAM + permission `0700`/`0600` pada `~/.local/share/rudmes/`.
- **Production Safety Guard:** Koneksi `Read-Only` menolak DML/DDL sebelum menyentuh jaringan; `DELETE`/`UPDATE` tanpa `WHERE`, `DROP`, dan `TRUNCATE` memunculkan dialog konfirmasi eksplisit.
- **No Silent Reconnect di Manual Transaction:** Jika koneksi putus di tengah transaksi manual, sesi ditandai `Broken` dan **tidak** di-reconnect diam-diam.
- **AI/Copilot & MCP Opt-in:** `rudmes-ai` (schema-only DDL guard) dan `rudmes-mcp` (read-only + allowlist + `stdio`/`127.0.0.1`) mati secara default (`0 MB` overhead).
