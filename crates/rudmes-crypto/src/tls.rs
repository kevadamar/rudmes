//! Strict `rustls` TLS/mTLS client configuration builder.
//!
//! Supports system root certificates, custom CA PEM bundles, and mTLS client
//! certificates/keys. Certificate validation is **never** disabled silently.

use rudmes_core::{AppError, ErrorCode, Result, TlsMode};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Parameters for building a `rustls::ClientConfig`.
#[derive(Debug, Clone, Default)]
pub struct TlsClientParams {
    pub mode: TlsMode,
    pub ca_cert_path: Option<PathBuf>,
    pub client_cert_path: Option<PathBuf>,
    pub client_key_path: Option<PathBuf>,
}

/// Ensures the process-wide `aws-lc-rs` crypto provider is installed (idempotent).
pub fn ensure_crypto_provider() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
}

/// Builds a strict `rustls::ClientConfig` matching `params`.
///
/// Returns `Ok(None)` when `params.mode == TlsMode::Disable`.
pub fn build_tls_client_config(params: &TlsClientParams) -> Result<Option<Arc<ClientConfig>>> {
    if params.mode == TlsMode::Disable {
        return Ok(None);
    }

    ensure_crypto_provider();
    let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());

    let root_store = build_root_store(params.ca_cert_path.as_deref())?;
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|e| {
            AppError::new(
                ErrorCode::Tls,
                format!("Failed to configure TLS versions: {e}"),
            )
            .with_source(e)
        })?;

    let config_builder = if matches!(params.mode, TlsMode::VerifyCa) {
        // Verify CA chain strictly while allowing non-matching hostnames (equivalent
        // to PostgreSQL `sslmode=verify-ca`).
        let base_verifier = rustls::client::WebPkiServerVerifier::builder_with_provider(
            Arc::new(root_store),
            provider,
        )
        .build()
        .map_err(|e| {
            AppError::new(
                ErrorCode::Tls,
                format!("Failed to initialize CA verifier: {e}"),
            )
            .with_source(e)
        })?;
        builder
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(VerifyCaOnlyVerifier(base_verifier)))
    } else {
        // `Prefer`, `Require`, and `VerifyFull` all enforce full CA + hostname validation.
        builder.with_root_certificates(root_store)
    };

    let config = match (&params.client_cert_path, &params.client_key_path) {
        (Some(cert_path), Some(key_path)) => {
            let certs = load_certs(cert_path)?;
            let key = load_private_key(key_path)?;
            config_builder
                .with_client_auth_cert(certs, key)
                .map_err(|e| {
                    AppError::new(
                        ErrorCode::Tls,
                        format!("Failed to load mTLS client identity: {e}"),
                    )
                    .with_remediation("Verify client certificate and private key match (PEM).")
                    .with_source(e)
                })?
        }
        (Some(_), None) | (None, Some(_)) => {
            return Err(AppError::new(
                ErrorCode::Tls,
                "Both client certificate and private key are required for mTLS",
            )
            .with_remediation("Provide both PEM paths or clear both fields."));
        }
        (None, None) => config_builder.with_no_client_auth(),
    };

    Ok(Some(Arc::new(config)))
}

fn build_root_store(ca_path: Option<&Path>) -> Result<RootCertStore> {
    let mut store = RootCertStore::empty();
    let native = rustls_native_certs::load_native_certs();
    for err in &native.errors {
        tracing::debug!(error = %err, "skipped unreadable system root certificate");
    }
    for cert in native.certs {
        if let Err(err) = store.add(cert) {
            tracing::debug!(error = %err, "skipped invalid system root certificate");
        }
    }

    if let Some(path) = ca_path {
        let certs = load_certs(path)?;
        if certs.is_empty() {
            return Err(AppError::new(
                ErrorCode::Tls,
                format!("No PEM certificates found in {}", path.display()),
            ));
        }
        for cert in certs {
            store.add(cert).map_err(|e| {
                AppError::new(
                    ErrorCode::Tls,
                    format!("Invalid CA certificate in {}: {e}", path.display()),
                )
                .with_source(e)
            })?;
        }
    }

    Ok(store)
}

/// Loads all X.509 certificates from a PEM file.
pub fn load_certs(path: &Path) -> Result<Vec<CertificateDer<'static>>> {
    let file = File::open(path).map_err(|e| {
        AppError::new(
            ErrorCode::Tls,
            format!("Failed to open certificate file {}: {e}", path.display()),
        )
        .with_source(e)
    })?;
    let mut reader = BufReader::new(file);
    let certs: std::result::Result<Vec<_>, _> = rustls_pemfile::certs(&mut reader).collect();
    certs.map_err(|e| {
        AppError::new(
            ErrorCode::Tls,
            format!(
                "Failed to parse PEM certificates in {}: {e}",
                path.display()
            ),
        )
        .with_source(e)
    })
}

/// Loads the first private key (PKCS#8, RSA, or SEC1) from a PEM file.
pub fn load_private_key(path: &Path) -> Result<PrivateKeyDer<'static>> {
    let file = File::open(path).map_err(|e| {
        AppError::new(
            ErrorCode::Tls,
            format!("Failed to open private key file {}: {e}", path.display()),
        )
        .with_source(e)
    })?;
    let mut reader = BufReader::new(file);
    rustls_pemfile::private_key(&mut reader)
        .map_err(|e| {
            AppError::new(
                ErrorCode::Tls,
                format!("Failed to parse private key {}: {e}", path.display()),
            )
            .with_source(e)
        })?
        .ok_or_else(|| {
            AppError::new(
                ErrorCode::Tls,
                format!("No private key found in {}", path.display()),
            )
        })
}

/// Verifies the server certificate chain against the trusted CA store without
/// requiring DNS hostname equality (`verify-ca` semantics). Signatures and expiry
/// remain strictly verified.
#[derive(Debug)]
struct VerifyCaOnlyVerifier(Arc<rustls::client::WebPkiServerVerifier>);

impl ServerCertVerifier for VerifyCaOnlyVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &ServerName<'_>,
        ocsp_response: &[u8],
        now: UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        match self
            .0
            .verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        {
            Ok(v) => Ok(v),
            Err(rustls::Error::InvalidCertificate(
                rustls::CertificateError::NotValidForName
                | rustls::CertificateError::NotValidForNameContext { .. },
            )) => Ok(ServerCertVerified::assertion()),
            Err(err) => Err(err),
        }
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.0.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.supported_verify_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disable_mode_returns_none() {
        let cfg = build_tls_client_config(&TlsClientParams {
            mode: TlsMode::Disable,
            ..Default::default()
        })
        .unwrap();
        assert!(cfg.is_none());
    }

    #[test]
    fn verify_full_and_verify_ca_build_configs() {
        let full = build_tls_client_config(&TlsClientParams {
            mode: TlsMode::VerifyFull,
            ..Default::default()
        })
        .unwrap();
        assert!(full.is_some());

        let ca = build_tls_client_config(&TlsClientParams {
            mode: TlsMode::VerifyCa,
            ..Default::default()
        })
        .unwrap();
        assert!(ca.is_some());
    }

    #[test]
    fn partial_mtls_config_is_rejected() {
        let err = build_tls_client_config(&TlsClientParams {
            mode: TlsMode::Require,
            client_cert_path: Some(PathBuf::from("/nonexistent/cert.pem")),
            client_key_path: None,
            ca_cert_path: None,
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::Tls);
    }
}
