//! OS Keychain wrapper (`keyring 4.2`) with zeroized buffers and test double.

use parking_lot::Mutex;
use rudmes_core::{AppError, DataSourceId, ErrorCode, Result, SecretString};
use std::collections::HashMap;
use std::sync::Arc;

/// Default Keychain service namespace for `rudmes`.
pub const KEYCHAIN_SERVICE: &str = "com.rudmes.desktop";

/// Generates a deterministic opaque Keychain key ID for a data source credential.
#[must_use]
pub fn default_secret_key_id(ds_id: DataSourceId, kind: &str) -> String {
    format!("rudmes:{ds_id}:{kind}")
}

/// Abstract secret store so headless tests avoid mutating the host Keychain.
pub trait SecretStore: Send + Sync {
    /// Stores `secret` under opaque `key_id`.
    fn set_secret(&self, key_id: &str, secret: &SecretString) -> Result<()>;

    /// Loads the secret for `key_id`, or `None` if absent.
    fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>>;

    /// Deletes the secret for `key_id` (idempotent when missing).
    fn delete_secret(&self, key_id: &str) -> Result<()>;
}

/// Production secret store backed by the native OS Keychain (macOS Keychain Services,
/// Windows Credential Manager, or Linux Secret Service).
#[derive(Debug, Clone)]
pub struct KeychainStore {
    service: String,
}

impl Default for KeychainStore {
    fn default() -> Self {
        Self::new(KEYCHAIN_SERVICE)
    }
}

impl KeychainStore {
    /// Creates a store scoped to the given OS Keychain service name.
    #[must_use]
    pub fn new(service: impl Into<String>) -> Self {
        Self {
            service: service.into(),
        }
    }

    fn entry(&self, key_id: &str) -> Result<keyring::Entry> {
        if key_id.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Secret key identifier cannot be empty",
            ));
        }
        keyring::Entry::new(&self.service, key_id).map_err(|e| {
            AppError::new(
                ErrorCode::Authentication,
                format!("Failed to access OS Keychain entry: {e}"),
            )
            .with_remediation("Ensure macOS Keychain / OS credential store is unlocked.")
            .with_source(e)
        })
    }
}

impl SecretStore for KeychainStore {
    fn set_secret(&self, key_id: &str, secret: &SecretString) -> Result<()> {
        let entry = self.entry(key_id)?;
        entry.set_password(secret.expose()).map_err(|e| {
            AppError::new(
                ErrorCode::Authentication,
                format!("Failed to save credential to OS Keychain: {e}"),
            )
            .with_remediation("Check Keychain access permissions for rudmes.")
            .with_source(e)
        })
    }

    fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>> {
        let entry = self.entry(key_id)?;
        match entry.get_password() {
            Ok(pw) => Ok(Some(SecretString::new(pw))),
            Err(keyring::Error::NoEntry) => Ok(None),
            Err(e) => Err(AppError::new(
                ErrorCode::Authentication,
                format!("Failed to read credential from OS Keychain: {e}"),
            )
            .with_remediation("Re-enter the password or unlock the OS Keychain.")
            .with_source(e)),
        }
    }

    fn delete_secret(&self, key_id: &str) -> Result<()> {
        let entry = self.entry(key_id)?;
        match entry.delete_credential() {
            Ok(()) | Err(keyring::Error::NoEntry) => Ok(()),
            Err(e) => Err(AppError::new(
                ErrorCode::Authentication,
                format!("Failed to remove credential from OS Keychain: {e}"),
            )
            .with_source(e)),
        }
    }
}

/// Zeroized in-memory secret store intended for unit tests and ephemeral sessions.
#[derive(Debug, Clone, Default)]
pub struct InMemorySecretStore {
    entries: Arc<Mutex<HashMap<String, SecretString>>>,
}

impl InMemorySecretStore {
    /// Creates an empty in-memory store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl SecretStore for InMemorySecretStore {
    fn set_secret(&self, key_id: &str, secret: &SecretString) -> Result<()> {
        self.entries
            .lock()
            .insert(key_id.to_string(), secret.clone());
        Ok(())
    }

    fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>> {
        Ok(self.entries.lock().get(key_id).cloned())
    }

    fn delete_secret(&self, key_id: &str) -> Result<()> {
        self.entries.lock().remove(key_id);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_secret_store_lifecycle() {
        let store = InMemorySecretStore::new();
        let ds_id = DataSourceId::new();
        let key_id = default_secret_key_id(ds_id, "db");
        let secret = SecretString::new("s3cr3t-pass");

        assert!(store.get_secret(&key_id).unwrap().is_none());
        store.set_secret(&key_id, &secret).unwrap();
        assert_eq!(
            store.get_secret(&key_id).unwrap().unwrap().expose(),
            "s3cr3t-pass"
        );
        store.delete_secret(&key_id).unwrap();
        assert!(store.get_secret(&key_id).unwrap().is_none());
        // Deleting missing key is idempotent.
        store.delete_secret(&key_id).unwrap();
    }

    #[test]
    fn key_id_contains_no_secret() {
        let ds_id = DataSourceId::new();
        let key_id = default_secret_key_id(ds_id, "ssh");
        assert!(key_id.starts_with("rudmes:"));
        assert!(key_id.ends_with(":ssh"));
    }
}
