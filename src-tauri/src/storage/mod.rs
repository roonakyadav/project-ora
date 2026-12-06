use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use rusqlite::Connection;

use self::connection::{
    DB_FILENAME, VerifiedConnectionPragmas, harden_sidecars_if_present,
    inspect_connection_security_pragmas, migrate_legacy_roaming_vault_if_needed,
    open_or_initialize_encrypted_db,
};

pub mod connection;
pub mod error;
pub mod key_provider;
pub mod migrations;
pub mod repository;
pub mod sync_repository;

pub use error::{StorageError, StorageStatus};
pub use key_provider::{
    DeviceIdentitySecret, IdentityKeyProvider, KeyProvider, MasterKey, MemoryIdentityKeyProvider,
    MemoryKeyProvider, OsKeyringProvider,
};

/// Thread-safe owner of the encrypted SQLCipher connection, recovery status, and keyring provider.
/// Holds a single unlocked connection in Rust across WebView create/destroy cycles to avoid
/// repeated keyring lookups or connection overhead.
pub struct StorageService {
    db_path: PathBuf,
    legacy_roaming_dir: Option<PathBuf>,
    key_provider: Arc<dyn KeyProvider>,
    conn: Mutex<Option<Connection>>,
    status: Mutex<StorageStatus>,
}

impl StorageService {
    /// Constructs a storage service bound to `<app_local_data_dir>/ora.db` using the native OS keyring,
    /// opening/verifying encryption immediately while capturing errors for recoverable UI reporting.
    pub fn initialize_native(app_local_data_dir: &Path) -> Self {
        let provider: Arc<dyn KeyProvider> = Arc::new(OsKeyringProvider::production());
        Self::initialize_with_provider(app_local_data_dir.join(DB_FILENAME), provider)
    }

    pub fn initialize_with_provider(db_path: PathBuf, key_provider: Arc<dyn KeyProvider>) -> Self {
        Self::initialize_with_provider_and_roaming(db_path, None, key_provider)
    }

    pub fn initialize_with_provider_and_roaming(
        db_path: PathBuf,
        legacy_roaming_dir: Option<PathBuf>,
        key_provider: Arc<dyn KeyProvider>,
    ) -> Self {
        let service = Self {
            db_path,
            legacy_roaming_dir,
            key_provider,
            conn: Mutex::new(None),
            status: Mutex::new(StorageStatus {
                ready: false,
                encrypted: false,
                cipher_version: None,
                journal_mode: None,
                keyring_backend: "OS Keyring",
                db_filename: DB_FILENAME,
                error_code: None,
                error_message: Some("Initializing encrypted storage...".to_owned()),
            }),
        };
        let _ = service.try_unlock_and_open();
        service
    }

    /// Strict opening constructor used by integration tests that want direct Result inspection.
    pub fn open_strict(
        db_path: PathBuf,
        key_provider: Arc<dyn KeyProvider>,
    ) -> Result<Self, StorageError> {
        let opened = open_or_initialize_encrypted_db(&db_path, key_provider.as_ref())?;
        let status = StorageStatus::ready(
            opened.cipher_version,
            opened.journal_mode,
            key_provider.backend_name(),
        );
        Ok(Self {
            db_path,
            legacy_roaming_dir: None,
            key_provider,
            conn: Mutex::new(Some(opened.conn)),
            status: Mutex::new(status),
        })
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    pub fn status(&self) -> StorageStatus {
        self.status
            .lock()
            .expect("storage status lock poisoned")
            .clone()
    }

    /// Non-blocking cached readiness check safe for tray event/UI guards.
    pub fn is_ready_cached(&self) -> bool {
        let status = self.status.lock().expect("storage status lock poisoned");
        status.ready && status.encrypted
    }

    /// Inspects live connection security PRAGMAs (`cipher_version`, `cipher_memory_security`,
    /// `temp_store`, `journal_mode`).
    pub fn verify_security_pragmas(&self) -> Result<VerifiedConnectionPragmas, StorageError> {
        self.with_connection(|conn| inspect_connection_security_pragmas(conn))
    }

    /// Attempts to unlock and verify SQLCipher storage if not yet initialized, preserving fail-closed
    /// safety on missing/mismatched keys or locked keyrings.
    pub fn try_unlock_and_open(&self) -> StorageStatus {
        let backend = self.key_provider.backend_name();
        let mut conn_guard = self.conn.lock().expect("storage connection lock poisoned");
        if conn_guard.is_some() {
            return self.status();
        }

        let open_attempt = (|| -> Result<connection::OpenDatabaseResult, StorageError> {
            if let Some(roaming_dir) = self.legacy_roaming_dir.as_deref()
                && let Some(local_dir) = self.db_path.parent()
            {
                migrate_legacy_roaming_vault_if_needed(
                    roaming_dir,
                    local_dir,
                    self.key_provider.as_ref(),
                )?;
            }
            open_or_initialize_encrypted_db(&self.db_path, self.key_provider.as_ref())
        })();

        let next_status = match open_attempt {
            Ok(opened) => {
                *conn_guard = Some(opened.conn);
                StorageStatus::ready(opened.cipher_version, opened.journal_mode, backend)
            }
            Err(err) => {
                eprintln!("[ora] {}", err.to_diagnostic_summary());
                StorageStatus::failed(&err, backend)
            }
        };

        *self.status.lock().expect("storage status lock poisoned") = next_status.clone();
        next_status
    }

    /// Executes an exclusive database operation against the unlocked SQLCipher connection,
    /// ensuring `-wal`, `-shm`, and `-journal` sidecars remain protected after every query.
    pub fn with_connection<F, T>(&self, op: F) -> Result<T, StorageError>
    where
        F: FnOnce(&mut Connection) -> Result<T, StorageError>,
    {
        let mut conn_guard = self.conn.lock().expect("storage connection lock poisoned");
        let conn = conn_guard
            .as_mut()
            .ok_or_else(|| StorageError::NotInitialized("vault_locked".to_owned()))?;

        let result = op(conn);
        let harden_result = harden_sidecars_if_present(&self.db_path);
        match (result, harden_result) {
            (Ok(value), Ok(())) => Ok(value),
            (Ok(_), Err(perm_err)) => Err(perm_err),
            (Err(op_err), _) => Err(op_err),
        }
    }

    /// Cleanly drops the managed SQLCipher connection on explicit application quit.
    pub fn shutdown(&self) {
        let mut conn_guard = self.conn.lock().expect("storage connection lock poisoned");
        if let Some(conn) = conn_guard.take()
            && let Err((remaining_conn, _)) = conn.close()
        {
            drop(remaining_conn);
        }
    }
}
