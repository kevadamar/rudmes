//! Strict `~/.ssh/known_hosts` verification with TOFU challenge & anti-MITM block.

use rudmes_core::{AppError, ErrorCode, Result};
use russh::keys::{HashAlg, PublicKey, known_hosts};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Result of checking a presented SSH server key against `known_hosts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostKeyCheckOutcome {
    /// Exact match found in `known_hosts`.
    Trusted,
    /// Host has not been seen before — requires explicit TOFU confirmation.
    Unknown { fingerprint_sha256: String },
    /// Recorded key for this host differs — **MITM risk, hard block!**
    Mismatch {
        line: usize,
        presented_fingerprint: String,
    },
}

/// Information passed to the UI modal when confirming a new SSH host (TOFU).
#[derive(Debug, Clone)]
pub struct HostKeyChallenge {
    pub host: String,
    pub port: u16,
    pub algorithm: String,
    pub fingerprint_sha256: String,
}

/// Explicit user decision on a [`HostKeyChallenge`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostKeyDecision {
    /// Accept once for this connection without modifying `known_hosts`.
    AcceptOnce,
    /// Accept and persist the host key to `~/.ssh/known_hosts`.
    AcceptAndSave,
    /// Reject and abort the SSH handshake.
    Reject,
}

/// Callback invoked only when connecting to an **unknown** SSH host.
/// Returning `HostKeyDecision::Reject` aborts the handshake.
pub type HostKeyPromptFn = Arc<dyn Fn(HostKeyChallenge) -> HostKeyDecision + Send + Sync>;

/// Returns the default `~/.ssh/known_hosts` path.
pub fn default_known_hosts_path() -> Result<PathBuf> {
    let home = dirs::home_dir()
        .ok_or_else(|| AppError::new(ErrorCode::SshHostKey, "Home directory not found"))?;
    Ok(home.join(".ssh").join("known_hosts"))
}

/// Checks `pubkey` for `(host, port)` against `known_hosts_path`.
///
/// Missing `known_hosts` is treated as `Unknown` (never auto-trusted!).
pub fn verify_host_key(
    host: &str,
    port: u16,
    pubkey: &PublicKey,
    known_hosts_path: &Path,
) -> Result<HostKeyCheckOutcome> {
    let fingerprint_sha256 = pubkey.fingerprint(HashAlg::Sha256).to_string();

    if !known_hosts_path.exists() {
        return Ok(HostKeyCheckOutcome::Unknown { fingerprint_sha256 });
    }

    let recorded_keys =
        known_hosts::known_host_keys_path(host, port, known_hosts_path).map_err(|e| {
            AppError::new(
                ErrorCode::SshHostKey,
                format!(
                    "Failed to verify host key against {}: {e}",
                    known_hosts_path.display()
                ),
            )
            .with_source(e)
        })?;

    // Compare cryptographic key material directly (ignoring optional OpenSSH
    // comments, since `ssh_key::PublicKey`'s `PartialEq` includes comments).
    let mut matched = false;
    for (line, recorded) in recorded_keys {
        if pubkey.algorithm() == recorded.algorithm() {
            if pubkey.key_data() == recorded.key_data() {
                matched = true;
            } else {
                return Ok(HostKeyCheckOutcome::Mismatch {
                    line,
                    presented_fingerprint: fingerprint_sha256,
                });
            }
        }
    }

    if matched {
        Ok(HostKeyCheckOutcome::Trusted)
    } else {
        Ok(HostKeyCheckOutcome::Unknown { fingerprint_sha256 })
    }
}

/// Persists a trusted server host key to `known_hosts_path` (creating `~/.ssh` if needed).
pub fn record_known_host(
    host: &str,
    port: u16,
    pubkey: &PublicKey,
    known_hosts_path: &Path,
) -> Result<()> {
    if let Some(parent) = known_hosts_path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            AppError::new(
                ErrorCode::SshHostKey,
                format!("Failed to create {}: {e}", parent.display()),
            )
            .with_source(e)
        })?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700));
        }
    }
    let normalized = PublicKey::new(pubkey.key_data().clone(), "");
    known_hosts::learn_known_hosts_path(host, port, &normalized, known_hosts_path).map_err(
        |e| {
            AppError::new(
                ErrorCode::SshHostKey,
                format!(
                    "Failed to write known_hosts {}: {e}",
                    known_hosts_path.display()
                ),
            )
            .with_source(e)
        },
    )?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(known_hosts_path, std::fs::Permissions::from_mode(0o600));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::ssh_key::public::{Ed25519PublicKey, KeyData};

    fn gen_key(seed: u8) -> PublicKey {
        PublicKey::new(KeyData::Ed25519(Ed25519PublicKey([seed; 32])), "test")
    }

    #[test]
    fn tofu_trust_and_mitm_mismatch_detection() {
        let dir = tempfile::tempdir().unwrap();
        let kh = dir.path().join("known_hosts");

        let real_key = gen_key(0x11);
        let evil_key = gen_key(0x22);

        // Unknown when known_hosts does not exist yet.
        assert!(matches!(
            verify_host_key("db.example.com", 22, &real_key, &kh).unwrap(),
            HostKeyCheckOutcome::Unknown { .. }
        ));

        // Record after user confirms TOFU.
        record_known_host("db.example.com", 22, &real_key, &kh).unwrap();
        assert_eq!(
            verify_host_key("db.example.com", 22, &real_key, &kh).unwrap(),
            HostKeyCheckOutcome::Trusted
        );

        // Changed key triggers hard Mismatch (MITM detection).
        assert!(matches!(
            verify_host_key("db.example.com", 22, &evil_key, &kh).unwrap(),
            HostKeyCheckOutcome::Mismatch { .. }
        ));
    }
}
