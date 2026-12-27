//! Pure-Rust SSH bastion / tunnel manager (`russh 0.67`).
//!
//! Security guarantees (`docs/04` §1.2):
//! - **Never** uses `accept_all_server_keys`.
//! - Strictly verifies server host keys against `~/.ssh/known_hosts`.
//! - Unknown hosts invoke the explicit TOFU fingerprint confirmation callback.
//! - Changed host keys are hard-blocked with [`rudmes_core::ErrorCode::SshHostKey`].

#![forbid(unsafe_code)]

pub mod config;
pub mod known_hosts;
pub mod tunnel;

pub use config::{ResolvedSshHost, SshConfigFile, parse_ssh_config};
pub use known_hosts::{
    HostKeyChallenge, HostKeyCheckOutcome, HostKeyDecision, HostKeyPromptFn,
    default_known_hosts_path, record_known_host, verify_host_key,
};
pub use tunnel::{SshTunnel, SshTunnelParams};
