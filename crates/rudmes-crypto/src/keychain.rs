//! OS Keychain credential storage (`keyring 4.2`) with session-scoped zeroized caching,
//! single-master-key AES-256-GCM encrypted local vault (matching DataGrip / SafeStorage),
//! and an in-memory test double.

use aws_lc_rs::aead::{AES_256_GCM, Aad, LessSafeKey, Nonce, UnboundKey};
use aws_lc_rs::rand::{SecureRandom as _, SystemRandom};
use base64::Engine as _;
use parking_lot::Mutex;
use rudmes_core::{AppError, DataSourceId, ErrorCode, Result, SecretString};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use zeroize::Zeroizing;

/// Default Keychain service namespace for `rudmes`.
pub const KEYCHAIN_SERVICE: &str = "com.rudmes.desktop";

/// Single OS Keychain entry holding the 256-bit master key for [`EncryptedVaultStore`].
pub const VAULT_MASTER_KEY_ID: &str = "rudmes:vault:master_key";

const VAULT_MAGIC: &[u8; 8] = b"RUDMESV1";
const VAULT_VERSION: u8 = 1;
const VAULT_AAD: &[u8] = b"rudmes-secrets-vault-v1";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 12;
const TAG_LEN: usize = 16;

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
/// Windows Credential Manager, or Linux Secret Service) with a session-scoped zeroized
/// cache so each Keychain entry is fetched at most once per app run.
#[derive(Debug, Clone)]
pub struct KeychainStore {
    service: String,
    cache: Arc<Mutex<HashMap<String, Option<SecretString>>>>,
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
            cache: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    /// Clears and zeroizes all session-cached secrets from memory.
    pub fn clear_cache(&self) {
        self.cache.lock().clear();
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
        })?;
        self.cache
            .lock()
            .insert(key_id.to_string(), Some(secret.clone()));
        Ok(())
    }

    fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>> {
        if key_id.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Secret key identifier cannot be empty",
            ));
        }
        if let Some(cached) = self.cache.lock().get(key_id) {
            return Ok(cached.clone());
        }
        let entry = self.entry(key_id)?;
        match entry.get_password() {
            Ok(pw) => {
                let sec = SecretString::new(pw);
                self.cache
                    .lock()
                    .insert(key_id.to_string(), Some(sec.clone()));
                Ok(Some(sec))
            }
            Err(keyring::Error::NoEntry) => {
                self.cache.lock().insert(key_id.to_string(), None);
                Ok(None)
            }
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
            Ok(()) | Err(keyring::Error::NoEntry) => {
                self.cache.lock().insert(key_id.to_string(), None);
                Ok(())
            }
            Err(e) => Err(AppError::new(
                ErrorCode::Authentication,
                format!("Failed to remove credential from OS Keychain: {e}"),
            )
            .with_source(e)),
        }
    }
}

/// Single-master-key AES-256-GCM encrypted credential vault (DataGrip / SafeStorage pattern).
///
/// Stores **exactly one** 256-bit random master key in OS Keychain (`rudmes:vault:master_key`),
/// and encrypts all database passwords, SSH passphrases, and AI API keys into an owner-only
/// (`0600`) authenticated vault file (`secrets.vault`).
///
/// Benefits:
/// - **At most 1 OS Keychain prompt** across all connections & API keys — even after updating
///   ad-hoc / open-source macOS builds (never N popups for N databases).
/// - **Zero plaintext secrets on disk**: authenticated AES-256-GCM with fresh 96-bit random
///   nonce per write and atomic `fsync` + `rename`.
/// - **Zeroized RAM**: master key, transient JSON buffers, and cached secrets are zeroized on drop.
/// - **Transparent legacy migration**: optionally falls back once to per-item Keychain entries
///   saved by earlier builds and migrates them into the vault automatically.
#[derive(Clone)]
pub struct EncryptedVaultStore {
    vault_path: PathBuf,
    master_store: Arc<dyn SecretStore>,
    legacy_fallback: Option<Arc<dyn SecretStore>>,
    state: Arc<Mutex<VaultState>>,
}

struct VaultState {
    master_key: Option<Zeroizing<[u8; KEY_LEN]>>,
    loaded: bool,
    entries: HashMap<String, SecretString>,
    legacy_checked: HashSet<String>,
}

impl std::fmt::Debug for EncryptedVaultStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let st = self.state.lock();
        f.debug_struct("EncryptedVaultStore")
            .field("vault_path", &self.vault_path)
            .field("loaded", &st.loaded)
            .field("entry_count", &st.entries.len())
            .finish()
    }
}

impl EncryptedVaultStore {
    /// Creates an encrypted vault at `vault_path` whose single 256-bit master key is stored
    /// in `master_store` (typically [`KeychainStore`]).
    #[must_use]
    pub fn new(
        vault_path: PathBuf,
        master_store: Arc<dyn SecretStore>,
        legacy_fallback: Option<Arc<dyn SecretStore>>,
    ) -> Self {
        Self {
            vault_path,
            master_store,
            legacy_fallback,
            state: Arc::new(Mutex::new(VaultState {
                master_key: None,
                loaded: false,
                entries: HashMap::new(),
                legacy_checked: HashSet::new(),
            })),
        }
    }

    /// Clears and zeroizes the in-memory master key and decrypted secret cache.
    pub fn lock_memory(&self) {
        let mut st = self.state.lock();
        st.master_key = None;
        st.entries.clear();
        st.loaded = false;
        st.legacy_checked.clear();
    }

    fn ensure_master_key_locked(
        &self,
        st: &mut VaultState,
        create_if_missing: bool,
    ) -> Result<Option<Zeroizing<[u8; KEY_LEN]>>> {
        if let Some(key) = &st.master_key {
            return Ok(Some(key.clone()));
        }
        if let Some(existing) = self.master_store.get_secret(VAULT_MASTER_KEY_ID)? {
            let decoded = base64::engine::general_purpose::STANDARD
                .decode(existing.expose().trim())
                .map_err(|e| {
                    AppError::new(
                        ErrorCode::Authentication,
                        format!("Invalid master key encoding in OS Keychain: {e}"),
                    )
                })?;
            let decoded = Zeroizing::new(decoded);
            if decoded.len() != KEY_LEN {
                return Err(AppError::new(
                    ErrorCode::Authentication,
                    "Unexpected master key length in OS Keychain",
                ));
            }
            let mut key = Zeroizing::new([0u8; KEY_LEN]);
            key.copy_from_slice(&decoded);
            st.master_key = Some(key.clone());
            return Ok(Some(key));
        }

        if !create_if_missing {
            return Ok(None);
        }

        let rng = SystemRandom::new();
        let mut raw = Zeroizing::new([0u8; KEY_LEN]);
        rng.fill(&mut *raw).map_err(|_| {
            AppError::new(
                ErrorCode::Internal,
                "Failed to generate random 256-bit vault master key",
            )
        })?;
        let encoded = SecretString::new(base64::engine::general_purpose::STANDARD.encode(*raw));
        self.master_store
            .set_secret(VAULT_MASTER_KEY_ID, &encoded)?;
        st.master_key = Some(raw.clone());
        Ok(Some(raw))
    }

    fn ensure_loaded_locked(&self, st: &mut VaultState) -> Result<()> {
        if st.loaded {
            return Ok(());
        }
        if !self.vault_path.exists() {
            st.loaded = true;
            return Ok(());
        }

        let bytes = fs::read(&self.vault_path).map_err(|e| {
            AppError::storage(format!(
                "Failed to read encrypted vault {}: {e}",
                self.vault_path.display()
            ))
            .with_source(e)
        })?;

        if bytes.len() < VAULT_MAGIC.len() + 1 + NONCE_LEN + TAG_LEN
            || &bytes[..VAULT_MAGIC.len()] != VAULT_MAGIC
            || bytes[VAULT_MAGIC.len()] != VAULT_VERSION
        {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Encrypted credential vault header is corrupted or unsupported",
            )
            .with_remediation("Restore secrets.vault from backup or re-save your credentials."));
        }

        let Some(master_key) = self.ensure_master_key_locked(st, false)? else {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Vault file exists but master key was not found in OS Keychain",
            )
            .with_remediation(
                "Unlock OS Keychain or remove secrets.vault and re-enter credentials.",
            ));
        };

        let nonce_start = VAULT_MAGIC.len() + 1;
        let ct_start = nonce_start + NONCE_LEN;
        let nonce = Nonce::try_assume_unique_for_key(&bytes[nonce_start..ct_start])
            .map_err(|_| AppError::new(ErrorCode::Authentication, "Invalid AES-GCM vault nonce"))?;

        let unbound = UnboundKey::new(&AES_256_GCM, &*master_key).map_err(|_| {
            AppError::new(ErrorCode::Internal, "Failed to initialize AES-256-GCM key")
        })?;
        let aead_key = LessSafeKey::new(unbound);

        let mut buf = Zeroizing::new(bytes[ct_start..].to_vec());
        let plaintext = aead_key
            .open_in_place(nonce, Aad::from(VAULT_AAD), &mut buf)
            .map_err(|_| {
                AppError::new(
                    ErrorCode::Authentication,
                    "Failed to decrypt credential vault (authentication tag mismatch)",
                )
                .with_remediation(
                    "Ensure the matching OS Keychain master key is available for this vault.",
                )
            })?;

        let raw_map: HashMap<String, String> = serde_json::from_slice(plaintext).map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!("Failed to parse decrypted credential vault: {e}"),
            )
        })?;
        st.entries = raw_map
            .into_iter()
            .map(|(k, v)| (k, SecretString::new(v)))
            .collect();
        st.loaded = true;
        Ok(())
    }

    fn persist_locked(&self, st: &mut VaultState) -> Result<()> {
        let Some(master_key) = self.ensure_master_key_locked(st, true)? else {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Unable to obtain vault master key",
            ));
        };

        let ordered: BTreeMap<&str, &str> = st
            .entries
            .iter()
            .map(|(k, v)| (k.as_str(), v.expose()))
            .collect();
        let mut buf = Zeroizing::new(serde_json::to_vec(&ordered).map_err(|e| {
            AppError::new(
                ErrorCode::Internal,
                format!("Failed to serialize credential vault: {e}"),
            )
        })?);

        let rng = SystemRandom::new();
        let mut nonce_bytes = [0u8; NONCE_LEN];
        rng.fill(&mut nonce_bytes)
            .map_err(|_| AppError::new(ErrorCode::Internal, "Failed to generate AES-GCM nonce"))?;
        let nonce = Nonce::assume_unique_for_key(nonce_bytes);

        let unbound = UnboundKey::new(&AES_256_GCM, &*master_key).map_err(|_| {
            AppError::new(ErrorCode::Internal, "Failed to initialize AES-256-GCM key")
        })?;
        let aead_key = LessSafeKey::new(unbound);
        aead_key
            .seal_in_place_append_tag(nonce, Aad::from(VAULT_AAD), &mut *buf)
            .map_err(|_| {
                AppError::new(ErrorCode::Internal, "Failed to encrypt credential vault")
            })?;

        let mut out = Vec::with_capacity(VAULT_MAGIC.len() + 1 + NONCE_LEN + buf.len());
        out.extend_from_slice(VAULT_MAGIC);
        out.push(VAULT_VERSION);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(&buf);

        atomic_write_secure(&self.vault_path, &out)
    }
}

impl SecretStore for EncryptedVaultStore {
    fn set_secret(&self, key_id: &str, secret: &SecretString) -> Result<()> {
        if key_id.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Secret key identifier cannot be empty",
            ));
        }
        let mut st = self.state.lock();
        self.ensure_loaded_locked(&mut st)?;
        st.entries.insert(key_id.to_string(), secret.clone());
        st.legacy_checked.insert(key_id.to_string());
        self.persist_locked(&mut st)
    }

    fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>> {
        if key_id.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Secret key identifier cannot be empty",
            ));
        }
        let mut st = self.state.lock();
        self.ensure_loaded_locked(&mut st)?;
        if let Some(found) = st.entries.get(key_id) {
            return Ok(Some(found.clone()));
        }

        // One-time transparent migration from pre-vault individual Keychain entries.
        if let Some(legacy) = &self.legacy_fallback
            && !st.legacy_checked.contains(key_id)
        {
            st.legacy_checked.insert(key_id.to_string());
            if let Some(migrated) = legacy.get_secret(key_id)? {
                st.entries.insert(key_id.to_string(), migrated.clone());
                if let Err(err) = self.persist_locked(&mut st) {
                    tracing::warn!(
                        error = %err,
                        "failed to persist migrated credential into encrypted vault"
                    );
                }
                return Ok(Some(migrated));
            }
        }
        Ok(None)
    }

    fn delete_secret(&self, key_id: &str) -> Result<()> {
        if key_id.trim().is_empty() {
            return Err(AppError::new(
                ErrorCode::Authentication,
                "Secret key identifier cannot be empty",
            ));
        }
        let mut st = self.state.lock();
        self.ensure_loaded_locked(&mut st)?;
        let removed = st.entries.remove(key_id).is_some();
        st.legacy_checked.insert(key_id.to_string());
        if removed {
            self.persist_locked(&mut st)?;
        }
        if let Some(legacy) = &self.legacy_fallback {
            let _ = legacy.delete_secret(key_id);
        }
        Ok(())
    }
}

fn atomic_write_secure(path: &Path, bytes: &[u8]) -> Result<()> {
    let parent = path.parent().ok_or_else(|| {
        AppError::storage(format!("Vault path has no parent: {}", path.display()))
    })?;
    fs::create_dir_all(parent).map_err(|e| {
        AppError::storage(format!(
            "Failed to create vault directory {}: {e}",
            parent.display()
        ))
        .with_source(e)
    })?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).map_err(|e| {
            AppError::storage(format!(
                "Failed to set 0700 permissions on {}: {e}",
                parent.display()
            ))
            .with_source(e)
        })?;
    }

    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("secrets.vault");
    let tmp_path = parent.join(format!(".{file_name}.tmp.{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp_path).map_err(|e| {
            AppError::storage(format!(
                "Failed to create temp vault {}: {e}",
                tmp_path.display()
            ))
            .with_source(e)
        })?;
        f.write_all(bytes).map_err(|e| {
            AppError::storage(format!("Failed to write temp vault: {e}")).with_source(e)
        })?;
        f.sync_all().map_err(|e| {
            AppError::storage(format!("Failed to sync temp vault: {e}")).with_source(e)
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        fs::set_permissions(&tmp_path, fs::Permissions::from_mode(0o600)).map_err(|e| {
            AppError::storage(format!(
                "Failed to set 0600 permissions on {}: {e}",
                tmp_path.display()
            ))
            .with_source(e)
        })?;
    }
    fs::rename(&tmp_path, path).map_err(|e| {
        let _ = fs::remove_file(&tmp_path);
        AppError::storage(format!(
            "Failed to atomically replace vault {}: {e}",
            path.display()
        ))
        .with_source(e)
    })?;
    Ok(())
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
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct CountingStore {
        inner: InMemorySecretStore,
        gets: AtomicUsize,
        sets: AtomicUsize,
    }

    impl CountingStore {
        fn new() -> Self {
            Self {
                inner: InMemorySecretStore::new(),
                gets: AtomicUsize::new(0),
                sets: AtomicUsize::new(0),
            }
        }
    }

    impl SecretStore for CountingStore {
        fn set_secret(&self, key_id: &str, secret: &SecretString) -> Result<()> {
            self.sets.fetch_add(1, Ordering::SeqCst);
            self.inner.set_secret(key_id, secret)
        }

        fn get_secret(&self, key_id: &str) -> Result<Option<SecretString>> {
            self.gets.fetch_add(1, Ordering::SeqCst);
            self.inner.get_secret(key_id)
        }

        fn delete_secret(&self, key_id: &str) -> Result<()> {
            self.inner.delete_secret(key_id)
        }
    }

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
        store.delete_secret(&key_id).unwrap();
    }

    #[test]
    fn key_id_contains_no_secret() {
        let ds_id = DataSourceId::new();
        let key_id = default_secret_key_id(ds_id, "ssh");
        assert!(key_id.starts_with("rudmes:"));
        assert!(key_id.ends_with(":ssh"));
    }

    #[test]
    fn encrypted_vault_uses_single_master_key_zero_plaintext_and_migrates_legacy() {
        let dir = tempfile::tempdir().unwrap();
        let vault_path = dir.path().join("secrets.vault");
        let master = Arc::new(CountingStore::new());
        let legacy = Arc::new(CountingStore::new());

        // Seed one legacy credential saved before vault migration.
        legacy
            .set_secret("rudmes:old-ds:db", &SecretString::new("legacy-mysql-pw"))
            .unwrap();

        let vault =
            EncryptedVaultStore::new(vault_path.clone(), master.clone(), Some(legacy.clone()));

        // Store 3 different secrets — master key should be generated & written ONCE.
        vault
            .set_secret("rudmes:ds1:db", &SecretString::new("pg-super-secret"))
            .unwrap();
        vault
            .set_secret("rudmes:ds2:ssh", &SecretString::new("ssh-passphrase"))
            .unwrap();
        vault
            .set_secret("rudmes:ai:api_key", &SecretString::new("sk-live-secret"))
            .unwrap();
        assert_eq!(master.sets.load(Ordering::SeqCst), 1);

        // Verify raw vault bytes on disk contain ZERO plaintext secrets.
        let disk_bytes = fs::read(&vault_path).unwrap();
        assert!(disk_bytes.starts_with(VAULT_MAGIC));
        let disk_lossy = String::from_utf8_lossy(&disk_bytes);
        assert!(!disk_lossy.contains("pg-super-secret"));
        assert!(!disk_lossy.contains("ssh-passphrase"));
        assert!(!disk_lossy.contains("sk-live-secret"));

        // Transparently migrates legacy entry into the vault on first lookup.
        assert_eq!(
            vault
                .get_secret("rudmes:old-ds:db")
                .unwrap()
                .unwrap()
                .expose(),
            "legacy-mysql-pw"
        );
        assert_eq!(legacy.gets.load(Ordering::SeqCst), 1);

        // Re-opening vault in a fresh app session performs ONLY 1 master-key get across all 4 secrets!
        let master_gets_before = master.gets.load(Ordering::SeqCst);
        let vault2 =
            EncryptedVaultStore::new(vault_path.clone(), master.clone(), Some(legacy.clone()));
        assert_eq!(
            vault2
                .get_secret("rudmes:ds1:db")
                .unwrap()
                .unwrap()
                .expose(),
            "pg-super-secret"
        );
        assert_eq!(
            vault2
                .get_secret("rudmes:ds2:ssh")
                .unwrap()
                .unwrap()
                .expose(),
            "ssh-passphrase"
        );
        assert_eq!(
            vault2
                .get_secret("rudmes:ai:api_key")
                .unwrap()
                .unwrap()
                .expose(),
            "sk-live-secret"
        );
        assert_eq!(
            vault2
                .get_secret("rudmes:old-ds:db")
                .unwrap()
                .unwrap()
                .expose(),
            "legacy-mysql-pw"
        );
        // Exactly 1 master key read, 0 legacy reads!
        assert_eq!(master.gets.load(Ordering::SeqCst) - master_gets_before, 1);
        assert_eq!(legacy.gets.load(Ordering::SeqCst), 1);

        // Wrong master key fails AES-256-GCM authentication tag cleanly.
        let wrong_master = Arc::new(InMemorySecretStore::new());
        wrong_master
            .set_secret(
                VAULT_MASTER_KEY_ID,
                &SecretString::new(base64::engine::general_purpose::STANDARD.encode([7u8; 32])),
            )
            .unwrap();
        let bad_vault = EncryptedVaultStore::new(vault_path, wrong_master, None);
        assert!(bad_vault.get_secret("rudmes:ds1:db").is_err());

        // Delete removes secret from vault and persists.
        vault2.delete_secret("rudmes:ds2:ssh").unwrap();
        assert!(vault2.get_secret("rudmes:ds2:ssh").unwrap().is_none());
    }
}
