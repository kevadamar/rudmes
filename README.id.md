# rudmes — DBMS Native dengan Rust + GPUI

[![License: Apache-2.0](https://img.shields.io/badge/license-Apache--2.0-blue.svg)](LICENSE)
[![CI](https://github.com/kevadamar/rudmes/actions/workflows/ci.yml/badge.svg)](https://github.com/kevadamar/rudmes/actions/workflows/ci.yml)
[![Rust 1.97+](https://img.shields.io/badge/rust-1.97%2B-orange.svg)](rust-toolchain.toml)

> **rudmes** (*Rust Database Management System*) adalah aplikasi desktop database client native berbasis **Rust + GPUI**, menjadikan **JetBrains DataGrip** sebagai referensi konseptual fitur & ergonomika dengan konsumsi memori idle rendah, startup cepat, dan rendering GPU native (tanpa JVM maupun Chromium).

*[Read in English →](README.md)*

---

## Hasil Pengukuran Aktual (macOS Apple Silicon `arm64`, Retina 2×)

| Metrik | IDE Database Berbasis JVM (Tipikal) | `rudmes` (Terukur) |
| :--- | :--- | :--- |
| **Ukuran Binary** | Ratusan MB hingga > 1 GB | **`44.94 MiB`** single native binary (fitur default) |
| **Runtime & Rendering** | JVM + Swing/Java2D + Chromium embedded | Native Rust + **GPUI 0.3.0** + `mimalloc 3.7.3` |
| **Warm First Frame** | Beberapa detik | **`~223 ms`** (`< 250 ms` gate) |
| **Katalog 10 DS + 5k Tabel** | Overhead heap tinggi | **`7.25 MB` RSS** (`0.50 ms` pencarian FTS5) |
| **Grid 100k × 20 (headless)** | Ratusan MB boxed object | **`15.10 MB`** columnar store / **`24.28 MB`** aktif |
| **Reklamasi Memori** | GC shrinking konservatif | **`100.0%`** OS RSS kembali (`phys_footprint` `22 MB` → `5.0 MB`) |
| **GUI Idle RSS** | ~1–2+ GB RSS | **`~93–104 MB`** (termasuk `~36 MB` framebuffer Retina `IOSurface`) |

---

## Build & Jalankan

```bash
git clone https://github.com/kevadamar/rudmes.git
cd rudmes

cargo build --release
./target/release/rudmes

# Atau aktifkan driver Tier-2/3 & fitur AI opsional
cargo build --release -p rudmes-app --features tier2-redis,tier2-mssql,tier2-mongo,tier2-clickhouse,tier3-all,ai

# Bundle macOS .app opsional
./scripts/package_macos_app.sh
```

## Dokumen Proyek

1. [01 — DataGrip Feature Reference](docs/01-datagrip-feature-reference.md)
2. [02 — Architecture & Implementation Plan](docs/02-rudmes-architecture-plan.md)
3. [03 — Master Todo & Verification Checklist](docs/03-rudmes-todo-tasks.md)
4. [04 — Quality Standards](docs/04-quality-security-ux-reliability.md)
5. [05 — User Guide, Shortcuts & Migration](docs/05-user-guide.md)

Lihat juga [CONTRIBUTING.md](CONTRIBUTING.md), [SECURITY.md](SECURITY.md), [NOTICE](NOTICE), dan [LICENSE](LICENSE).

## Lisensi & Disclaimer

Dirilis di bawah lisensi **Apache License 2.0** ([LICENSE](LICENSE), [NOTICE](NOTICE)).

**rudmes** adalah proyek open-source independen. *JetBrains* dan *DataGrip* adalah merek dagang JetBrains s.r.o.; `rudmes` tidak berafiliasi dengan maupun menyalin kode/aset proprietary milik JetBrains.
