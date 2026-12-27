# Security Policy

## Reporting a Vulnerability

Because **rudmes** connects directly to databases and handles credentials, please **do not** report security vulnerabilities in public GitHub issues.

Instead, report them privately via GitHub Security Advisories:

- https://github.com/kevadamar/rudmes/security/advisories/new

Include as much detail as possible (affected crate/file, reproduction steps, and potential impact). We aim to acknowledge reports promptly and coordinate a fix before public disclosure.

## Supported Versions

| Version / Branch | Supported |
| :--- | :---: |
| `main` (`0.1.x`) | Yes |

## Security Design Summary

- **Zero plaintext secrets on disk:** credentials, SSH passphrases, and API keys are stored in the OS Keychain (`keyring`), wrapped with `zeroize` in memory, and redacted in logs and crash dumps. Local storage enforces `0700` / `0600` permissions on Unix.
- **Strict SSH host verification:** verifies `~/.ssh/known_hosts` with interactive TOFU fingerprint confirmation and blocks MITM mismatches.
- **Injection safety:** internal metadata queries are parameterized, identifier quoting is dialect-aware (`quote_ident()`), and native CLI dump/restore runs via `Command::args` without shell invocation (`sh -c`).
- **Memory safety:** `#![forbid(unsafe_code)]` is enforced on all 22 library crates. Only a small macOS telemetry/reclaim module (`crates/rudmes-app/src/memory.rs`) uses documented `unsafe` FFI blocks.
- **Opt-in AI & MCP:** both `rudmes-ai` (schema-only guard, no row data sent) and `rudmes-mcp` (`stdio` / read-only / allowlist) are disabled by default.
