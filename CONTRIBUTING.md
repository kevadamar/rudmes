# Contributing to `rudmes`

Thank you for contributing to **rudmes**!

## Prerequisites

- **Rust** `1.97+` (pinned via `rust-toolchain.toml`) with `rustfmt` and `clippy`.
- **macOS (Apple Silicon):** Xcode Command Line Tools (`runtime_shaders` is enabled by default so the optional Xcode `MetalToolchain` is not required).
- **Linux:** `libxkbcommon-dev libxkbcommon-x11-dev libwayland-dev libxcb1-dev libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libssl-dev pkg-config libfontconfig1-dev libasound2-dev`.
- **Optional (live DB tests):** Docker.

## Development Workflow

Direct pushes to `main` are blocked for everyone (including repository owners) via GitHub Rulesets. Always create a dedicated branch for every feature, fix, performance improvement, or chore, and merge via Pull Request once CI checks pass:

```bash
git clone https://github.com/kevadamar/rudmes.git
cd rudmes

# Create a feature/fix branch (`feat/*`, `fix/*`, `perf/*`, `docs/*`, `chore/*`)
git checkout -b feat/my-improvement

# Check formatting, lints, and tests
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

# Run in release mode
cargo run --release
```

### Optional Feature Flags

Tier-2/Tier-3 drivers and AI features are optional so the default desktop binary stays under `< 45 MiB`:

```bash
# Enable individual optional features
cargo check -p rudmes-app --features tier2-redis,tier2-mssql,tier2-mongo,tier2-clickhouse,tier3-all,ai

# Embedded DuckDB (downloads prebuilt libduckdb via download-lib)
cargo test -p rudmes-driver-duckdb --features native-duckdb
```

### Running Live Database Integration Tests

```bash
# Start any containers you need from docker-compose.dev.yml, then run ignored tests:
cargo test -p rudmes-driver-postgres -- --ignored
cargo test -p rudmes-driver-mysql -- --ignored
cargo test -p rudmes-driver-redis -- --ignored
cargo test -p rudmes-driver-mongo -- --ignored
cargo test -p rudmes-driver-clickhouse -- --ignored
cargo test -p rudmes-driver-mssql -- --ignored
```

### Fuzzing

```bash
cargo +nightly fuzz run --fuzz-dir fuzz fuzz_sql_splitter -- -max_total_time=30
```

## Coding & Quality Rules

- Keep `#![forbid(unsafe_code)]` on every library crate.
- Zero-panic production policy: no `unwrap()`, `expect()`, `panic!()`, `todo!()`, `unimplemented!()`, or `dbg!()` in non-test code.
- Never commit secrets, `.env` files, local databases (`*.db`), or generated artifacts.
- Make sure `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings`, and `cargo test --workspace` pass before opening a Pull Request.
- Keep commits focused and descriptive using Conventional Commits (`feat:`, `fix:`, `docs:`, `test:`, `ci:`).

## License

By contributing, you agree that your contributions will be licensed under the **Apache License 2.0** (see [LICENSE](LICENSE)).
