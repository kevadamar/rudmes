//! Pure-Rust SSH local port forwarding tunnel (`russh 0.67`) with ProxyJump
//! support, keepalive, strict `known_hosts` enforcement, and RAII cleanup.

use crate::config::SshConfigFile;
use crate::known_hosts::{
    HostKeyChallenge, HostKeyCheckOutcome, HostKeyDecision, HostKeyPromptFn,
    default_known_hosts_path, record_known_host, verify_host_key,
};
use rudmes_core::{AppError, ErrorCode, Result, SecretString, SshAuthKind, SshConfig};
use russh::client::{self, Handle, Handler};
use russh::keys::agent::client::AgentClient;
use russh::keys::{HashAlg, PrivateKeyWithHashAlg, PublicKeyOrCertificate, load_secret_key};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;
use tokio::net::TcpListener;
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

/// Parameters for opening an SSH local port-forwarding tunnel.
pub struct SshTunnelParams {
    pub config: SshConfig,
    /// Optional password (for `SshAuthKind::Password`) or key passphrase.
    pub secret: Option<SecretString>,
    /// Target database host as seen from the SSH bastion.
    pub target_host: String,
    /// Target database port as seen from the SSH bastion.
    pub target_port: u16,
    /// Override `known_hosts` path (defaults to `~/.ssh/known_hosts`).
    pub known_hosts_path: Option<PathBuf>,
    /// Explicit callback for unknown hosts (TOFU). If `None`, unknown hosts are rejected.
    pub host_key_prompt: Option<HostKeyPromptFn>,
}

impl std::fmt::Debug for SshTunnelParams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshTunnelParams")
            .field("host", &self.config.host)
            .field("port", &self.config.port)
            .field("target_host", &self.target_host)
            .field("target_port", &self.target_port)
            .finish_non_exhaustive()
    }
}

/// Active SSH tunnel forwarding `local_addr` → `remote` over an encrypted channel.
///
/// Dropping this handle cancels the forwarding loop and cleans up the listener.
pub struct SshTunnel {
    local_addr: SocketAddr,
    cancel: CancellationToken,
    forward_task: JoinHandle<()>,
    _session: Arc<Handle<StrictHostKeyHandler>>,
}

impl std::fmt::Debug for SshTunnel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SshTunnel")
            .field("local_addr", &self.local_addr)
            .finish_non_exhaustive()
    }
}

impl SshTunnel {
    /// Local loopback address (`127.0.0.1:<ephemeral_port>`) the DB driver should connect to.
    #[must_use]
    pub const fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    /// Returns `true` if the underlying SSH session or local forwarding loop has terminated.
    #[must_use]
    pub fn is_closed(&self) -> bool {
        self._session.is_closed() || self.forward_task.is_finished()
    }

    /// Opens an SSH tunnel (including optional `ProxyJump` bastion hop).
    pub async fn open(params: SshTunnelParams) -> Result<Self> {
        let ssh_cfg_file = SshConfigFile::load_default();
        let resolved = ssh_cfg_file.resolve(&params.config.host);

        let host = resolved
            .hostname
            .unwrap_or_else(|| params.config.host.clone());
        let port = if params.config.port == 0 {
            resolved.port.unwrap_or(22)
        } else {
            params.config.port
        };
        let username = if params.config.username.is_empty() {
            resolved.user.unwrap_or_default()
        } else {
            params.config.username.clone()
        };
        let proxy_jump = params.config.proxy_jump.clone().or(resolved.proxy_jump);
        let known_hosts_path = match params.known_hosts_path.clone() {
            Some(p) => p,
            None => default_known_hosts_path()?,
        };

        let keepalive_secs = if params.config.keepalive_secs > 0 {
            params.config.keepalive_secs
        } else {
            30
        };
        let keepalive_interval = Some(Duration::from_secs(keepalive_secs));

        let mut raw_client_cfg = client::Config::default();
        raw_client_cfg.keepalive_interval = keepalive_interval;
        raw_client_cfg.keepalive_max = 3;
        let client_config = Arc::new(raw_client_cfg);

        let handler = StrictHostKeyHandler {
            host: host.clone(),
            port,
            known_hosts_path: known_hosts_path.clone(),
            prompt: params.host_key_prompt.clone(),
        };

        let mut session = if let Some(jump_spec) = proxy_jump {
            let (jump_user, jump_host, jump_port) = parse_jump_spec(&jump_spec, &username);
            let jump_resolved = ssh_cfg_file.resolve(&jump_host);
            let jh = jump_resolved.hostname.unwrap_or(jump_host);
            let jp = if jump_port == 0 {
                jump_resolved.port.unwrap_or(22)
            } else {
                jump_port
            };
            let ju = if jump_user.is_empty() {
                jump_resolved.user.unwrap_or_else(|| username.clone())
            } else {
                jump_user
            };

            let jump_handler = StrictHostKeyHandler {
                host: jh.clone(),
                port: jp,
                known_hosts_path: known_hosts_path.clone(),
                prompt: params.host_key_prompt.clone(),
            };
            let mut jump_session =
                client::connect(client_config.clone(), (jh.as_str(), jp), jump_handler)
                    .await
                    .map_err(map_ssh_err("connect ProxyJump bastion"))?;
            authenticate(
                &mut jump_session,
                &ju,
                &SshAuthKind::Agent,
                None,
                jump_resolved.identity_file,
            )
            .await?;

            let channel = jump_session
                .channel_open_direct_tcpip(&host, u32::from(port), "127.0.0.1", 0)
                .await
                .map_err(map_ssh_err("open ProxyJump forwarding channel"))?;

            client::connect_stream(client_config, channel.into_stream(), handler)
                .await
                .map_err(map_ssh_err("connect SSH target over ProxyJump"))?
        } else {
            client::connect(client_config, (host.as_str(), port), handler)
                .await
                .map_err(map_ssh_err("connect SSH bastion"))?
        };

        authenticate(
            &mut session,
            &username,
            &params.config.auth,
            params.secret.as_ref(),
            resolved.identity_file,
        )
        .await?;

        let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Failed to bind local SSH tunnel port: {e}"),
            )
            .with_source(e)
        })?;
        let local_addr = listener.local_addr().map_err(|e| {
            AppError::new(
                ErrorCode::Connection,
                format!("Failed to read local tunnel address: {e}"),
            )
            .with_source(e)
        })?;

        let session = Arc::new(session);
        let cancel = CancellationToken::new();
        let loop_cancel = cancel.clone();
        let loop_session = session.clone();
        let target_host = params.target_host;
        let target_port = u32::from(params.target_port);

        let forward_task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    accepted = listener.accept() => {
                        let Ok((mut inbound, peer)) = accepted else {
                            break;
                        };
                        let sess = loop_session.clone();
                        let th = target_host.clone();
                        tokio::spawn(async move {
                            let Ok(channel) = sess
                                .channel_open_direct_tcpip(
                                    th,
                                    target_port,
                                    peer.ip().to_string(),
                                    u32::from(peer.port()),
                                )
                                .await
                            else {
                                return;
                            };
                            let mut outbound = channel.into_stream();
                            let _ = tokio::io::copy_bidirectional(&mut inbound, &mut outbound).await;
                        });
                    }
                }
            }
        });

        tracing::info!(
            local = %local_addr,
            bastion = %host,
            port,
            "SSH tunnel established"
        );

        Ok(Self {
            local_addr,
            cancel,
            forward_task,
            _session: session,
        })
    }

    /// Gracefully shuts down the local listener and background forwarding loop.
    pub async fn close(self) {
        self.cancel.cancel();
        let _ = self
            ._session
            .disconnect(russh::Disconnect::ByApplication, "", "en")
            .await;
        self.forward_task.abort();
    }
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.forward_task.abort();
    }
}

async fn authenticate(
    session: &mut Handle<StrictHostKeyHandler>,
    username: &str,
    auth: &SshAuthKind,
    secret: Option<&SecretString>,
    config_identity: Option<PathBuf>,
) -> Result<()> {
    let ok = match auth {
        SshAuthKind::Password => {
            let pw = secret.ok_or_else(|| {
                AppError::new(
                    ErrorCode::Authentication,
                    "SSH password authentication requires a password from Keychain",
                )
            })?;
            session
                .authenticate_password(username, pw.expose())
                .await
                .map_err(map_ssh_err("SSH password authentication"))?
                .success()
        }
        SshAuthKind::PrivateKey { key_path } => {
            let path = if key_path.is_empty() {
                config_identity.ok_or_else(|| {
                    AppError::new(ErrorCode::Authentication, "SSH private key path is empty")
                })?
            } else {
                PathBuf::from(key_path)
            };
            let passphrase = secret.map(SecretString::expose);
            let key = load_secret_key(&path, passphrase).map_err(|e| {
                AppError::new(
                    ErrorCode::Authentication,
                    format!("Failed to load SSH private key {}: {e}", path.display()),
                )
                .with_remediation("Check key path and passphrase stored in Keychain.")
                .with_source(e)
            })?;
            let hash_alg = if key.algorithm().is_rsa() {
                Some(HashAlg::Sha256)
            } else {
                None
            };
            session
                .authenticate_publickey(
                    username,
                    PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg),
                )
                .await
                .map_err(map_ssh_err("SSH public key authentication"))?
                .success()
        }
        SshAuthKind::Agent => {
            #[cfg(unix)]
            let mut agent = {
                let sock = std::env::var("SSH_AUTH_SOCK").map_err(|_| {
                    AppError::new(
                        ErrorCode::Authentication,
                        "SSH agent socket (SSH_AUTH_SOCK) is not set",
                    )
                    .with_remediation(
                        "Start ssh-agent or switch SSH auth to Private Key / Password.",
                    )
                })?;
                AgentClient::connect_uds(sock).await.map_err(|e| {
                    AppError::new(
                        ErrorCode::Authentication,
                        format!("Failed to connect to ssh-agent: {e}"),
                    )
                })?
            };
            #[cfg(windows)]
            let mut agent = {
                let pipe = std::env::var("SSH_AUTH_SOCK")
                    .unwrap_or_else(|_| r"\\.\pipe\openssh-ssh-agent".to_string());
                AgentClient::connect_named_pipe(pipe).await.map_err(|e| {
                    AppError::new(
                        ErrorCode::Authentication,
                        format!("Failed to connect to Windows OpenSSH agent: {e}"),
                    )
                    .with_remediation(
                        "Start the OpenSSH Authentication Agent service or switch SSH auth to Private Key / Password.",
                    )
                })?
            };
            let identities = agent.request_identities().await.map_err(|e| {
                AppError::new(
                    ErrorCode::Authentication,
                    format!("Failed to list ssh-agent identities: {e}"),
                )
            })?;
            let mut authenticated = false;
            for identity in identities {
                let pubkey = match identity {
                    russh::keys::agent::AgentIdentity::PublicKey { key, .. } => key,
                    russh::keys::agent::AgentIdentity::Certificate { certificate, .. } => {
                        russh::keys::PublicKey::new(certificate.public_key().clone(), "")
                    }
                };
                if let Ok(res) = session
                    .authenticate_publickey_with(username, pubkey, None, &mut agent)
                    .await
                    && res.success()
                {
                    authenticated = true;
                    break;
                }
            }
            authenticated
        }
    };

    if !ok {
        return Err(AppError::new(
            ErrorCode::Authentication,
            format!("SSH authentication failed for user '{username}'"),
        )
        .with_remediation("Verify username, key, passphrase, or ssh-agent identities."));
    }
    Ok(())
}

fn parse_jump_spec(spec: &str, default_user: &str) -> (String, String, u16) {
    let first = spec.split(',').next().unwrap_or(spec).trim();
    let (user, host_port) = match first.split_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (default_user.to_string(), first),
    };
    let (host, port) = match host_port.rsplit_once(':') {
        Some((h, p)) => (h.to_string(), p.parse::<u16>().unwrap_or(22)),
        None => (host_port.to_string(), 22),
    };
    (user, host, port)
}

fn map_ssh_err(context: &'static str) -> impl FnOnce(russh::Error) -> AppError {
    move |e| AppError::new(ErrorCode::Connection, format!("Failed to {context}: {e}"))
}

struct StrictHostKeyHandler {
    host: String,
    port: u16,
    known_hosts_path: PathBuf,
    prompt: Option<HostKeyPromptFn>,
}

impl Handler for StrictHostKeyHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let pubkey_owned: russh::keys::PublicKey;
        let pubkey = match server_public_key {
            PublicKeyOrCertificate::PublicKey { key, .. } => key,
            PublicKeyOrCertificate::Certificate(cert) => {
                pubkey_owned = russh::keys::PublicKey::new(cert.public_key().clone(), "");
                &pubkey_owned
            }
        };

        let outcome = verify_host_key(&self.host, self.port, pubkey, &self.known_hosts_path);
        match outcome {
            Ok(HostKeyCheckOutcome::Trusted) => Ok(true),
            Ok(HostKeyCheckOutcome::Unknown { fingerprint_sha256 }) => {
                let Some(prompt) = &self.prompt else {
                    tracing::warn!(
                        host = %self.host,
                        port = self.port,
                        fingerprint = %fingerprint_sha256,
                        "SSH host key not in known_hosts and no TOFU prompt configured; rejecting"
                    );
                    return Ok(false);
                };
                let decision = prompt(HostKeyChallenge {
                    host: self.host.clone(),
                    port: self.port,
                    algorithm: pubkey.algorithm().to_string(),
                    fingerprint_sha256,
                });
                match decision {
                    HostKeyDecision::AcceptOnce => Ok(true),
                    HostKeyDecision::AcceptAndSave => {
                        if let Err(err) =
                            record_known_host(&self.host, self.port, pubkey, &self.known_hosts_path)
                        {
                            tracing::error!(error = %err, "failed to persist SSH host key");
                            return Ok(false);
                        }
                        Ok(true)
                    }
                    HostKeyDecision::Reject => Ok(false),
                }
            }
            Ok(HostKeyCheckOutcome::Mismatch {
                line,
                presented_fingerprint,
            }) => {
                tracing::error!(
                    host = %self.host,
                    port = self.port,
                    line,
                    fingerprint = %presented_fingerprint,
                    "SECURITY ALERT: SSH host key CHANGED — blocking connection (possible MITM)!"
                );
                Ok(false)
            }
            Err(err) => {
                tracing::error!(error = %err, "failed to verify SSH known_hosts");
                Ok(false)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proxy_jump_specs() {
        assert_eq!(
            parse_jump_spec("ops@bastion.internal:2222", "alice"),
            ("ops".into(), "bastion.internal".into(), 2222)
        );
        assert_eq!(
            parse_jump_spec("bastion.internal", "alice"),
            ("alice".into(), "bastion.internal".into(), 22)
        );
    }
}
