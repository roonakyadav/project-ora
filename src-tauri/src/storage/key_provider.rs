use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};

use keyring_core::api::CredentialStoreApi;
use keyring_core::{CredentialStore, Entry, Error as KeyringError};
use subtle::ConstantTimeEq;
use uuid::Uuid;
use zeroize::{Zeroize, ZeroizeOnDrop, Zeroizing};

use super::error::StorageError;

pub const MASTER_KEY_LEN: usize = 32;
pub const KEYRING_SERVICE: &str = "ai.projectora.oratray";
pub const KEYRING_ACCOUNT: &str = "sqlcipher-master-key-v1";
pub const IDENTITY_KEYRING_ACCOUNT: &str = "device-identity-v1";
pub const IDENTITY_SECRET_MAGIC: &[u8; 6] = b"ORAID1";
pub const IDENTITY_SECRET_LEN: usize = 86;

/// Independent device identity secrets (`device_id || noise_static_secret || ed25519_signing_secret`)
/// stored exclusively in the OS keyring (`device-identity-v1`), completely separate from `MasterKey`.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct DeviceIdentitySecret([u8; IDENTITY_SECRET_LEN]);

impl fmt::Debug for DeviceIdentitySecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("DeviceIdentitySecret([REDACTED])")
    }
}

impl PartialEq for DeviceIdentitySecret {
    fn eq(&self, other: &Self) -> bool {
        bool::from(self.0.ct_eq(&other.0))
    }
}

impl Eq for DeviceIdentitySecret {}

impl DeviceIdentitySecret {
    /// Generates a brand new random UUIDv4 device ID and independent 256-bit X25519/Ed25519 secrets
    /// using the operating system CSPRNG.
    pub fn generate() -> Result<Self, StorageError> {
        let mut raw = [0u8; IDENTITY_SECRET_LEN];
        raw[..6].copy_from_slice(IDENTITY_SECRET_MAGIC);
        let device_uuid = Uuid::new_v4();
        raw[6..22].copy_from_slice(device_uuid.as_bytes());

        let mut noise_sec = Zeroizing::new([0u8; 32]);
        let mut signing_sec = Zeroizing::new([0u8; 32]);
        getrandom::fill(noise_sec.as_mut())
            .map_err(|_| StorageError::CryptoRng("csprng_noise_key_failed".to_owned()))?;
        getrandom::fill(signing_sec.as_mut())
            .map_err(|_| StorageError::CryptoRng("csprng_signing_key_failed".to_owned()))?;

        raw[22..54].copy_from_slice(noise_sec.as_ref());
        raw[54..86].copy_from_slice(signing_sec.as_ref());
        Ok(Self(raw))
    }

    pub fn from_bytes(slice: &[u8]) -> Result<Self, StorageError> {
        if slice.len() != IDENTITY_SECRET_LEN || &slice[..6] != IDENTITY_SECRET_MAGIC {
            return Err(StorageError::InvalidKeyMaterial(format!(
                "invalid_identity_secret_len_{}",
                slice.len()
            )));
        }
        let mut raw = [0u8; IDENTITY_SECRET_LEN];
        raw.copy_from_slice(slice);
        Ok(Self(raw))
    }

    pub fn as_bytes(&self) -> &[u8; IDENTITY_SECRET_LEN] {
        &self.0
    }

    pub fn device_id(&self) -> String {
        let mut uuid_bytes = [0u8; 16];
        uuid_bytes.copy_from_slice(&self.0[6..22]);
        Uuid::from_bytes(uuid_bytes).hyphenated().to_string()
    }

    pub fn noise_static_secret(&self) -> Zeroizing<[u8; 32]> {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&self.0[22..54]);
        out
    }

    pub fn signing_secret(&self) -> Zeroizing<[u8; 32]> {
        let mut out = Zeroizing::new([0u8; 32]);
        out.copy_from_slice(&self.0[54..86]);
        out
    }
}

/// Platform-independent abstraction for persisting/retrieving device sync identities in OS keyring.
pub trait IdentityKeyProvider: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn get_identity(&self) -> Result<Option<DeviceIdentitySecret>, StorageError>;
    fn set_identity(&self, secret: &DeviceIdentitySecret) -> Result<(), StorageError>;
    fn delete_identity(&self) -> Result<(), StorageError>;
}

/// 256-bit cryptographic master key held in zeroized memory and redacted from Debug formatting.
#[derive(Clone, Zeroize, ZeroizeOnDrop)]
pub struct MasterKey([u8; MASTER_KEY_LEN]);

impl fmt::Debug for MasterKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("MasterKey([REDACTED])")
    }
}

impl PartialEq for MasterKey {
    fn eq(&self, other: &Self) -> bool {
        // Constant-style fold to avoid short-circuiting on matching prefix bytes in tests/checks.
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl Eq for MasterKey {}

impl MasterKey {
    /// Generates a cryptographically secure 256-bit master key via OS CSPRNG (`getrandom`).
    pub fn generate() -> Result<Self, StorageError> {
        let mut bytes = [0u8; MASTER_KEY_LEN];
        getrandom::fill(&mut bytes)
            .map_err(|_| StorageError::CryptoRng("csprng_fill_failed".to_owned()))?;
        Ok(Self(bytes))
    }

    /// Validates raw 256-bit key material retrieved from credential storage.
    pub fn from_bytes(slice: &[u8]) -> Result<Self, StorageError> {
        if slice.len() != MASTER_KEY_LEN {
            return Err(StorageError::InvalidKeyMaterial(format!(
                "invalid_length_{}",
                slice.len()
            )));
        }
        let mut bytes = [0u8; MASTER_KEY_LEN];
        bytes.copy_from_slice(slice);
        Ok(Self(bytes))
    }

    pub fn as_bytes(&self) -> &[u8; MASTER_KEY_LEN] {
        &self.0
    }

    /// Formats the 256-bit key as SQLCipher's raw `x'<64 hex digits>'` blob spec inside zeroized memory.
    /// Passed directly to `sqlite3_key_v2` without SQL string interpolation.
    pub fn to_sqlcipher_raw_key_spec(&self) -> Zeroizing<Vec<u8>> {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = Zeroizing::new(Vec::with_capacity(MASTER_KEY_LEN * 2 + 3));
        out.extend_from_slice(b"x'");
        for &byte in &self.0 {
            out.push(HEX[(byte >> 4) as usize]);
            out.push(HEX[(byte & 0x0f) as usize]);
        }
        out.push(b'\'');
        out
    }
}

/// Platform-independent abstraction for retrieving and storing SQLCipher master keys.
pub trait KeyProvider: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn get_key(&self) -> Result<Option<MasterKey>, StorageError>;
    fn set_key(&self, key: &MasterKey) -> Result<(), StorageError>;
}

/// Pluggable backend factory over `keyring_core::CredentialStore` allowing store creation to be
/// retried cleanly whenever OS credential services become available after transient startup failures.
pub trait CredentialStoreBackend: Send + Sync {
    fn backend_name(&self) -> &'static str;
    fn create_store(&self) -> Result<Arc<CredentialStore>, KeyringError>;
    fn write_modifiers(&self) -> Option<HashMap<&'static str, &'static str>> {
        None
    }
}

/// Native platform backend connecting directly via `keyring-core` store crates without caching
/// startup failures globally in a process-wide `LazyLock`.
#[derive(Debug, Default)]
pub struct NativeCredentialStoreBackend;

impl CredentialStoreBackend for NativeCredentialStoreBackend {
    fn backend_name(&self) -> &'static str {
        OsKeyringProvider::native_backend_label()
    }

    fn create_store(&self) -> Result<Arc<CredentialStore>, KeyringError> {
        #[cfg(all(
            unix,
            not(any(target_os = "macos", target_os = "ios", target_os = "android"))
        ))]
        {
            let store = zbus_secret_service_keyring_store::Store::new()?;
            Ok(store as Arc<CredentialStore>)
        }

        #[cfg(target_os = "windows")]
        {
            let store = windows_native_keyring_store::Store::new()?;
            Ok(store as Arc<CredentialStore>)
        }

        #[cfg(target_os = "macos")]
        {
            let store = apple_native_keyring_store::keychain::Store::new()?;
            Ok(store as Arc<CredentialStore>)
        }

        #[cfg(not(any(
            target_os = "windows",
            target_os = "macos",
            all(
                unix,
                not(any(target_os = "macos", target_os = "ios", target_os = "android"))
            )
        )))]
        {
            Err(KeyringError::NoDefaultStore)
        }
    }

    fn write_modifiers(&self) -> Option<HashMap<&'static str, &'static str>> {
        #[cfg(target_os = "windows")]
        {
            // Scope newly persisted Windows vault credentials strictly to the local machine
            // (CRED_PERSIST_LOCAL_MACHINE) rather than AD-roaming Enterprise persistence, while
            // leaving read operations untouched (`None` modifiers).
            Some(HashMap::from([("persistence", "Local")]))
        }
        #[cfg(not(target_os = "windows"))]
        {
            None
        }
    }
}

/// Recoverable native OS credential store provider powered by `keyring-core`:
/// Linux Secret Service (`zbus`), Windows Credential Manager (`Local`), and macOS Keychain.
pub struct OsKeyringProvider {
    service: String,
    account: String,
    backend: Arc<dyn CredentialStoreBackend>,
    cached_store: Mutex<Option<Arc<CredentialStore>>>,
}

impl fmt::Debug for OsKeyringProvider {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OsKeyringProvider")
            .field("service", &self.service)
            .field("backend", &self.backend.backend_name())
            .finish()
    }
}

impl Clone for OsKeyringProvider {
    fn clone(&self) -> Self {
        Self {
            service: self.service.clone(),
            account: self.account.clone(),
            backend: Arc::clone(&self.backend),
            cached_store: Mutex::new(None),
        }
    }
}

impl Default for OsKeyringProvider {
    fn default() -> Self {
        Self::production()
    }
}

impl OsKeyringProvider {
    pub fn production() -> Self {
        Self::for_app_identifier(KEYRING_SERVICE)
    }

    pub fn for_app_identifier(identifier: &str) -> Self {
        Self::for_app_identifier_account(identifier, KEYRING_ACCOUNT)
    }

    pub fn for_app_identifier_identity(identifier: &str) -> Self {
        Self::for_app_identifier_account(identifier, IDENTITY_KEYRING_ACCOUNT)
    }

    pub fn for_app_identifier_account(identifier: &str, account: &str) -> Self {
        let trimmed = identifier.trim();
        let service = if trimmed.is_empty() {
            KEYRING_SERVICE.to_owned()
        } else {
            trimmed.to_owned()
        };
        Self::with_identity(service, account)
    }

    /// Custom identity constructor intended for isolated tests or per-app-identifier separation.
    pub fn with_identity(service: impl Into<String>, account: impl Into<String>) -> Self {
        Self::with_backend(service, account, Arc::new(NativeCredentialStoreBackend))
    }

    pub fn with_backend(
        service: impl Into<String>,
        account: impl Into<String>,
        backend: Arc<dyn CredentialStoreBackend>,
    ) -> Self {
        Self {
            service: service.into(),
            account: account.into(),
            backend,
            cached_store: Mutex::new(None),
        }
    }

    pub fn native_backend_label() -> &'static str {
        #[cfg(target_os = "linux")]
        {
            "Linux Secret Service"
        }
        #[cfg(target_os = "windows")]
        {
            "Windows Credential Manager"
        }
        #[cfg(target_os = "macos")]
        {
            "macOS Keychain"
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows", target_os = "macos")))]
        {
            "OS Keyring"
        }
    }

    /// Clears any cached backend connection so the next operation forces a fresh store reconnect.
    pub fn reset_cached_store(&self) {
        *self
            .cached_store
            .lock()
            .expect("keyring store cache lock poisoned") = None;
    }

    fn get_or_connect_store(&self) -> Result<(Arc<CredentialStore>, bool), KeyringError> {
        let mut guard = self
            .cached_store
            .lock()
            .expect("keyring store cache lock poisoned");
        if let Some(existing) = guard.as_ref() {
            return Ok((Arc::clone(existing), true));
        }
        // Only cache Ok(store); transient Err never latches across retry attempts.
        let store = self.backend.create_store()?;
        *guard = Some(Arc::clone(&store));
        Ok((store, false))
    }

    fn build_entry(
        &self,
        store: &dyn CredentialStoreApi,
        modifiers: Option<&HashMap<&str, &str>>,
    ) -> Result<Entry, KeyringError> {
        store.build(&self.service, &self.account, modifiers)
    }

    fn execute_with_recovery<F, T>(
        &self,
        is_write: bool,
        modifiers: Option<HashMap<&'static str, &'static str>>,
        mut op: F,
    ) -> Result<T, StorageError>
    where
        F: FnMut(&Entry) -> Result<T, KeyringError>,
    {
        let mod_ref_storage: Option<HashMap<&str, &str>> = modifiers
            .as_ref()
            .map(|m| m.iter().map(|(&k, &v)| (k, v)).collect());
        let mod_ref = mod_ref_storage.as_ref();

        let (store, was_cached) = self
            .get_or_connect_store()
            .map_err(|err| map_keyring_error(&err, is_write))?;

        let first_attempt = self
            .build_entry(store.as_ref(), mod_ref)
            .and_then(|entry| op(&entry));

        match first_attempt {
            Ok(value) => Ok(value),
            Err(err) if was_cached && is_recoverable_store_error(&err) => {
                // Invalidate stale D-Bus/session store handle and attempt one fresh reconnect.
                self.reset_cached_store();
                let (fresh_store, _) = self
                    .get_or_connect_store()
                    .map_err(|retry_err| map_keyring_error(&retry_err, is_write))?;
                self.build_entry(fresh_store.as_ref(), mod_ref)
                    .and_then(|entry| op(&entry))
                    .map_err(|retry_err| {
                        if is_recoverable_store_error(&retry_err) {
                            self.reset_cached_store();
                        }
                        map_keyring_error(&retry_err, is_write)
                    })
            }
            Err(err) => {
                if is_recoverable_store_error(&err) {
                    self.reset_cached_store();
                }
                Err(map_keyring_error(&err, is_write))
            }
        }
    }

    fn get_raw_secret(&self) -> Result<Option<Zeroizing<Vec<u8>>>, StorageError> {
        self.execute_with_recovery(false, None, |entry| match entry.get_secret() {
            Ok(secret) => Ok(Some(Zeroizing::new(secret))),
            Err(KeyringError::NoEntry) => Ok(None),
            Err(err) => Err(err),
        })
    }

    fn set_raw_secret(&self, secret: &[u8]) -> Result<(), StorageError> {
        let modifiers = self.backend.write_modifiers();
        self.execute_with_recovery(true, modifiers, |entry| entry.set_secret(secret))
    }

    pub fn delete_entry(&self) -> Result<(), StorageError> {
        match self.execute_with_recovery(false, None, |entry| entry.delete_credential()) {
            Ok(()) => Ok(()),
            // Deleting an already-absent test credential returns Ok(()) safely.
            Err(StorageError::KeyringUnavailable(ref code)) if code == "no_entry" => Ok(()),
            Err(err) => Err(err),
        }
    }
}

impl KeyProvider for OsKeyringProvider {
    fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    fn get_key(&self) -> Result<Option<MasterKey>, StorageError> {
        match self.get_raw_secret()? {
            Some(raw) => MasterKey::from_bytes(&raw).map(Some),
            None => Ok(None),
        }
    }

    fn set_key(&self, key: &MasterKey) -> Result<(), StorageError> {
        self.set_raw_secret(key.as_bytes())
    }
}

impl IdentityKeyProvider for OsKeyringProvider {
    fn backend_name(&self) -> &'static str {
        self.backend.backend_name()
    }

    fn get_identity(&self) -> Result<Option<DeviceIdentitySecret>, StorageError> {
        match self.get_raw_secret()? {
            Some(raw) => DeviceIdentitySecret::from_bytes(&raw).map(Some),
            None => Ok(None),
        }
    }

    fn set_identity(&self, secret: &DeviceIdentitySecret) -> Result<(), StorageError> {
        self.set_raw_secret(secret.as_bytes())
    }

    fn delete_identity(&self) -> Result<(), StorageError> {
        self.delete_entry()
    }
}

fn is_recoverable_store_error(err: &KeyringError) -> bool {
    matches!(
        err,
        KeyringError::NoStorageAccess(_)
            | KeyringError::PlatformFailure(_)
            | KeyringError::NoDefaultStore
    )
}

fn map_keyring_error(err: &KeyringError, is_write: bool) -> StorageError {
    match err {
        KeyringError::NoEntry => StorageError::KeyringUnavailable("no_entry".to_owned()),
        KeyringError::NoStorageAccess(_) => {
            if is_write {
                StorageError::KeyringWriteFailed("storage_locked_or_inaccessible".to_owned())
            } else {
                StorageError::KeyringUnavailable("storage_locked_or_inaccessible".to_owned())
            }
        }
        KeyringError::NoDefaultStore => {
            if is_write {
                StorageError::KeyringWriteFailed("no_default_store".to_owned())
            } else {
                StorageError::KeyringUnavailable("no_default_store".to_owned())
            }
        }
        KeyringError::BadEncoding(_) | KeyringError::BadDataFormat(_, _) => {
            StorageError::InvalidKeyMaterial("invalid_stored_encoding".to_owned())
        }
        KeyringError::Ambiguous(_) => {
            StorageError::InvalidKeyMaterial("ambiguous_credential_entries".to_owned())
        }
        KeyringError::PlatformFailure(_) => {
            if is_write {
                StorageError::KeyringWriteFailed("platform_failure".to_owned())
            } else {
                StorageError::KeyringUnavailable("platform_failure".to_owned())
            }
        }
        KeyringError::NotSupportedByStore(_) => {
            if is_write {
                StorageError::KeyringWriteFailed("not_supported_by_store".to_owned())
            } else {
                StorageError::KeyringUnavailable("not_supported_by_store".to_owned())
            }
        }
        KeyringError::TooLong(_, _) | KeyringError::Invalid(_, _) => {
            StorageError::InvalidKeyMaterial("invalid_credential_specifier".to_owned())
        }
        _ => {
            if is_write {
                StorageError::KeyringWriteFailed("unexpected_keyring_error".to_owned())
            } else {
                StorageError::KeyringUnavailable("unexpected_keyring_error".to_owned())
            }
        }
    }
}

/// Configurable in-memory `KeyProvider` for security tests simulating locked, missing, corrupt,
/// or mismatched key states without mutating the user's real OS keyring.
#[derive(Debug, Default)]
pub struct MemoryKeyProvider {
    state: Mutex<MemoryKeyState>,
}

#[derive(Debug, Default)]
struct MemoryKeyState {
    key: Option<Zeroizing<Vec<u8>>>,
    locked_or_unavailable: bool,
    fail_writes: bool,
    write_count: usize,
}

impl MemoryKeyProvider {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn with_key(key: MasterKey) -> Self {
        Self {
            state: Mutex::new(MemoryKeyState {
                key: Some(Zeroizing::new(key.as_bytes().to_vec())),
                ..MemoryKeyState::default()
            }),
        }
    }

    pub fn set_locked(&self, locked: bool) {
        self.state
            .lock()
            .expect("memory key lock poisoned")
            .locked_or_unavailable = locked;
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.state
            .lock()
            .expect("memory key lock poisoned")
            .fail_writes = fail;
    }

    pub fn clear_key(&self) {
        self.state.lock().expect("memory key lock poisoned").key = None;
    }

    pub fn replace_raw_blob(&self, bytes: Vec<u8>) {
        self.state.lock().expect("memory key lock poisoned").key = Some(Zeroizing::new(bytes));
    }

    pub fn write_count(&self) -> usize {
        self.state
            .lock()
            .expect("memory key lock poisoned")
            .write_count
    }

    pub fn current_key(&self) -> Option<MasterKey> {
        let state = self.state.lock().expect("memory key lock poisoned");
        state
            .key
            .as_ref()
            .and_then(|bytes| MasterKey::from_bytes(bytes).ok())
    }
}

impl KeyProvider for MemoryKeyProvider {
    fn backend_name(&self) -> &'static str {
        "MemoryKeyProvider"
    }

    fn get_key(&self) -> Result<Option<MasterKey>, StorageError> {
        let state = self.state.lock().expect("memory key lock poisoned");
        if state.locked_or_unavailable {
            return Err(StorageError::KeyringUnavailable(
                "simulated_locked_keyring".to_owned(),
            ));
        }
        match &state.key {
            None => Ok(None),
            Some(bytes) => MasterKey::from_bytes(bytes).map(Some),
        }
    }

    fn set_key(&self, key: &MasterKey) -> Result<(), StorageError> {
        let mut state = self.state.lock().expect("memory key lock poisoned");
        if state.locked_or_unavailable {
            return Err(StorageError::KeyringUnavailable(
                "simulated_locked_keyring".to_owned(),
            ));
        }
        if state.fail_writes {
            return Err(StorageError::KeyringWriteFailed(
                "simulated_write_failure".to_owned(),
            ));
        }
        state.key = Some(Zeroizing::new(key.as_bytes().to_vec()));
        state.write_count += 1;
        Ok(())
    }
}

/// Configurable in-memory `IdentityKeyProvider` for isolated sync and security tests without touching
/// the real OS credential store.
#[derive(Debug, Default)]
pub struct MemoryIdentityKeyProvider {
    state: Mutex<MemoryKeyState>,
}

impl MemoryIdentityKeyProvider {
    pub fn empty() -> Self {
        Self::default()
    }

    pub fn with_identity(secret: DeviceIdentitySecret) -> Self {
        Self {
            state: Mutex::new(MemoryKeyState {
                key: Some(Zeroizing::new(secret.as_bytes().to_vec())),
                ..MemoryKeyState::default()
            }),
        }
    }

    pub fn set_locked(&self, locked: bool) {
        self.state
            .lock()
            .expect("memory identity lock poisoned")
            .locked_or_unavailable = locked;
    }

    pub fn set_fail_writes(&self, fail: bool) {
        self.state
            .lock()
            .expect("memory identity lock poisoned")
            .fail_writes = fail;
    }

    pub fn clear(&self) {
        self.state
            .lock()
            .expect("memory identity lock poisoned")
            .key = None;
    }

    pub fn replace_raw_blob(&self, bytes: Vec<u8>) {
        self.state
            .lock()
            .expect("memory identity lock poisoned")
            .key = Some(Zeroizing::new(bytes));
    }

    pub fn write_count(&self) -> usize {
        self.state
            .lock()
            .expect("memory identity lock poisoned")
            .write_count
    }

    pub fn current_identity(&self) -> Option<DeviceIdentitySecret> {
        let state = self.state.lock().expect("memory identity lock poisoned");
        state
            .key
            .as_ref()
            .and_then(|bytes| DeviceIdentitySecret::from_bytes(bytes).ok())
    }
}

impl IdentityKeyProvider for MemoryIdentityKeyProvider {
    fn backend_name(&self) -> &'static str {
        "MemoryIdentityKeyProvider"
    }

    fn get_identity(&self) -> Result<Option<DeviceIdentitySecret>, StorageError> {
        let state = self.state.lock().expect("memory identity lock poisoned");
        if state.locked_or_unavailable {
            return Err(StorageError::KeyringUnavailable(
                "simulated_locked_identity_keyring".to_owned(),
            ));
        }
        match &state.key {
            None => Ok(None),
            Some(bytes) => DeviceIdentitySecret::from_bytes(bytes).map(Some),
        }
    }

    fn set_identity(&self, secret: &DeviceIdentitySecret) -> Result<(), StorageError> {
        let mut state = self.state.lock().expect("memory identity lock poisoned");
        if state.locked_or_unavailable {
            return Err(StorageError::KeyringUnavailable(
                "simulated_locked_identity_keyring".to_owned(),
            ));
        }
        if state.fail_writes {
            return Err(StorageError::KeyringWriteFailed(
                "simulated_identity_write_failure".to_owned(),
            ));
        }
        state.key = Some(Zeroizing::new(secret.as_bytes().to_vec()));
        state.write_count += 1;
        Ok(())
    }

    fn delete_identity(&self) -> Result<(), StorageError> {
        let mut state = self.state.lock().expect("memory identity lock poisoned");
        if state.locked_or_unavailable {
            return Err(StorageError::KeyringUnavailable(
                "simulated_locked_identity_keyring".to_owned(),
            ));
        }
        state.key = None;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

    use keyring_core::api::{CredentialApi, CredentialPersistence};
    use keyring_core::mock::Store as MockCoreStore;

    use super::*;

    type SeenModifiersLog = Arc<Mutex<Vec<Option<HashMap<String, String>>>>>;

    struct ToggleLockStore {
        inner: Arc<CredentialStore>,
        locked_flag: Arc<AtomicBool>,
        seen_modifiers: SeenModifiersLog,
    }

    struct ToggleLockCred {
        inner: Entry,
        locked_flag: Arc<AtomicBool>,
    }

    impl CredentialApi for ToggleLockCred {
        fn set_secret(&self, secret: &[u8]) -> keyring_core::Result<()> {
            if self.locked_flag.load(Ordering::SeqCst) {
                return Err(KeyringError::NoStorageAccess("locked".into()));
            }
            self.inner.set_secret(secret)
        }

        fn get_secret(&self) -> keyring_core::Result<Vec<u8>> {
            if self.locked_flag.load(Ordering::SeqCst) {
                return Err(KeyringError::NoStorageAccess("locked".into()));
            }
            self.inner.get_secret()
        }

        fn delete_credential(&self) -> keyring_core::Result<()> {
            self.inner.delete_credential()
        }

        fn get_credential(&self) -> keyring_core::Result<Option<Arc<keyring_core::Credential>>> {
            Ok(None)
        }

        fn get_specifiers(&self) -> Option<(String, String)> {
            self.inner.get_specifiers()
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }
    }

    impl CredentialStoreApi for ToggleLockStore {
        fn vendor(&self) -> String {
            "RecoverableMockStore".to_owned()
        }

        fn id(&self) -> String {
            "recoverable-mock".to_owned()
        }

        fn build(
            &self,
            service: &str,
            user: &str,
            modifiers: Option<&HashMap<&str, &str>>,
        ) -> keyring_core::Result<Entry> {
            let captured = modifiers.map(|m| {
                m.iter()
                    .map(|(&k, &v)| (k.to_owned(), v.to_owned()))
                    .collect()
            });
            self.seen_modifiers.lock().unwrap().push(captured);
            let inner = self.inner.build(service, user, None)?;
            Ok(Entry::new_with_credential(Arc::new(ToggleLockCred {
                inner,
                locked_flag: Arc::clone(&self.locked_flag),
            })))
        }

        fn as_any(&self) -> &dyn std::any::Any {
            self
        }

        fn persistence(&self) -> CredentialPersistence {
            CredentialPersistence::ProcessOnly
        }
    }

    struct WrapperBackend {
        fail_store_init: Arc<AtomicBool>,
        init_attempts: Arc<AtomicUsize>,
        locked_secret: Arc<AtomicBool>,
        seen_modifiers: SeenModifiersLog,
        core_store: Arc<CredentialStore>,
    }

    impl CredentialStoreBackend for WrapperBackend {
        fn backend_name(&self) -> &'static str {
            "MockRecoverableKeyring"
        }

        fn create_store(&self) -> Result<Arc<CredentialStore>, KeyringError> {
            self.init_attempts.fetch_add(1, Ordering::SeqCst);
            if self.fail_store_init.load(Ordering::SeqCst) {
                return Err(KeyringError::PlatformFailure("dbus unavailable".into()));
            }
            let wrapped = Arc::new(ToggleLockStore {
                inner: Arc::clone(&self.core_store),
                locked_flag: Arc::clone(&self.locked_secret),
                seen_modifiers: Arc::clone(&self.seen_modifiers),
            });
            Ok(wrapped as Arc<CredentialStore>)
        }

        fn write_modifiers(&self) -> Option<HashMap<&'static str, &'static str>> {
            Some(HashMap::from([("persistence", "Local")]))
        }
    }

    #[test]
    fn master_key_debug_is_redacted_and_sqlcipher_format_matches_raw_hex() {
        let key = MasterKey::from_bytes(&[0xab; MASTER_KEY_LEN]).unwrap();
        let debug_str = format!("{key:?}");
        assert_eq!(debug_str, "MasterKey([REDACTED])");
        assert!(!debug_str.contains("ab"));

        let spec = key.to_sqlcipher_raw_key_spec();
        assert_eq!(spec.len(), 67);
        assert!(spec.starts_with(b"x'"));
        assert!(spec.ends_with(b"'"));
        assert_eq!(&spec[2..66], &b"ab".repeat(32)[..]);
    }

    #[test]
    fn recoverable_backend_does_not_latch_init_failure_and_applies_modifiers_only_on_write() {
        let fail_store_init = Arc::new(AtomicBool::new(true));
        let init_attempts = Arc::new(AtomicUsize::new(0));
        let locked_secret = Arc::new(AtomicBool::new(false));
        let seen_modifiers = Arc::new(Mutex::new(Vec::new()));
        let core_store: Arc<CredentialStore> = MockCoreStore::new().unwrap();

        let backend = Arc::new(WrapperBackend {
            fail_store_init: Arc::clone(&fail_store_init),
            init_attempts: Arc::clone(&init_attempts),
            locked_secret: Arc::clone(&locked_secret),
            seen_modifiers: Arc::clone(&seen_modifiers),
            core_store,
        });

        let provider = OsKeyringProvider::with_backend(
            "ai.projectora.oratray.test",
            "recoverable-backend-test",
            backend,
        );

        // 1. Initial store startup failure must fail cleanly without caching the error.
        let err = provider.get_key().unwrap_err();
        assert!(matches!(err, StorageError::KeyringUnavailable(_)));
        assert_eq!(init_attempts.load(Ordering::SeqCst), 1);

        // 2. Service comes up -> next call succeeds without restarting process!
        fail_store_init.store(false, Ordering::SeqCst);
        assert!(provider.get_key().unwrap().is_none());
        assert_eq!(init_attempts.load(Ordering::SeqCst), 2);

        // 3. Write sends persistence=Local modifier; subsequent read uses None modifiers.
        let key = MasterKey::generate().unwrap();
        provider.set_key(&key).unwrap();
        assert_eq!(provider.get_key().unwrap(), Some(key.clone()));

        // 4. Transient store lock forces reconnect and recovers cleanly once unlocked.
        locked_secret.store(true, Ordering::SeqCst);
        assert!(matches!(
            provider.get_key(),
            Err(StorageError::KeyringUnavailable(_))
        ));
        locked_secret.store(false, Ordering::SeqCst);
        assert_eq!(provider.get_key().unwrap(), Some(key));

        let mods = seen_modifiers.lock().unwrap();
        assert_eq!(mods[0], None);
        assert_eq!(
            mods[1]
                .as_ref()
                .and_then(|m| m.get("persistence"))
                .map(String::as_str),
            Some("Local")
        );
        assert_eq!(mods[2], None);
    }

    #[test]
    fn windows_native_backend_uses_local_persistence_only_on_writes() {
        let backend = NativeCredentialStoreBackend;
        #[cfg(target_os = "windows")]
        assert_eq!(
            backend.write_modifiers(),
            Some(HashMap::from([("persistence", "Local")]))
        );
        #[cfg(not(target_os = "windows"))]
        assert_eq!(backend.write_modifiers(), None);
    }

    #[test]
    fn device_identity_secret_round_trips_and_rejects_corrupted_bytes() {
        let secret = DeviceIdentitySecret::generate().expect("generate identity secret");
        let encoded = secret.as_bytes();
        assert_eq!(encoded.len(), 86);
        assert_eq!(&encoded[..6], b"ORAID1");

        let decoded = DeviceIdentitySecret::from_bytes(encoded).expect("decode valid identity");
        assert_eq!(decoded.device_id(), secret.device_id());
        assert_eq!(decoded.noise_static_secret(), secret.noise_static_secret());
        assert_eq!(decoded.signing_secret(), secret.signing_secret());

        let dbg = format!("{secret:?}");
        assert!(dbg.contains("[REDACTED]"));

        let mut bad_magic = encoded.to_vec();
        bad_magic[0] = b'X';
        assert!(DeviceIdentitySecret::from_bytes(&bad_magic).is_err());

        let truncated = &encoded[..85];
        assert!(DeviceIdentitySecret::from_bytes(truncated).is_err());

        let provider = MemoryIdentityKeyProvider::empty();
        assert!(provider.get_identity().unwrap().is_none());
        provider.set_identity(&secret).unwrap();
        let fetched = provider.get_identity().unwrap().unwrap();
        assert_eq!(fetched.device_id(), secret.device_id());
        assert_eq!(fetched.noise_static_secret(), secret.noise_static_secret());
        assert_eq!(fetched.signing_secret(), secret.signing_secret());
    }
}
