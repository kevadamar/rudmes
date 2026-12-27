//! OS Keychain credential storage, memory hygiene, and strict `rustls` TLS loaders.
//!
//! No plaintext credentials are ever written to disk. Secret buffers use
//! [`SecretString`] (`zeroize` on drop), and TLS configurations never silently
//! bypass certificate verification.

#![forbid(unsafe_code)]

pub mod keychain;
pub mod tls;

pub use keychain::{
    EncryptedVaultStore, InMemorySecretStore, KEYCHAIN_SERVICE, KeychainStore, SecretStore,
    VAULT_MASTER_KEY_ID, default_secret_key_id,
};
pub use tls::{TlsClientParams, build_tls_client_config, ensure_crypto_provider};
