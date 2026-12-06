use std::path::PathBuf;

use serde::Serialize;
use thiserror::Error;

/// Explicit storage layer failures covering OS keyring, SQLCipher, migrations, and repository validation.
#[derive(Debug, Error)]
pub enum StorageError {
    #[error("OS credential store is locked or unavailable: {0}")]
    KeyringUnavailable(String),

    #[error("failed to store encryption master key in OS credential store: {0}")]
    KeyringWriteFailed(String),

    #[error("stored encryption key material is malformed: {0}")]
    InvalidKeyMaterial(String),

    #[error("cryptographic random generator failed: {0}")]
    CryptoRng(String),

    #[error(
        "encrypted database already exists at '{0}', but its master key is missing from the OS credential store"
    )]
    MissingKeyForExistingDatabase(PathBuf),

    #[error(
        "encrypted database at '{0}' could not be unlocked with the stored master key or is corrupted"
    )]
    CorruptOrWrongKey(PathBuf),

    #[error("SQLCipher verification failed: {0}")]
    CipherUnavailable(String),

    #[error("required SQLCipher security pragma '{pragma}' failed verification: {reason}")]
    SecurityPragmaFailed {
        pragma: &'static str,
        reason: String,
    },

    #[error("database migration v{version} failed: {reason}")]
    MigrationFailed { version: i64, reason: String },

    #[error("legacy Roaming vault migration failed: {reason}")]
    RoamingMigrationFailed { reason: String },

    #[error(
        "encrypted database initialization failed ({init_error}); cleanup failed ({cleanup_detail})"
    )]
    DatabaseInitCleanupFailed {
        #[source]
        init_error: Box<StorageError>,
        cleanup_detail: String,
    },

    #[error("storage is not initialized: {0}")]
    NotInitialized(String),

    #[error("invalid input: {0}")]
    InvalidInput(String),

    #[error("invalid promise state transition: {0}")]
    InvalidStateTransition(String),

    #[error("promise not found: {0}")]
    NotFound(String),

    #[error("sync device identity unavailable: {0}")]
    SyncIdentityUnavailable(String),

    #[error("sync conflict resolution failed: {0}")]
    SyncConflictError(String),

    #[error("filesystem error: {0}")]
    Io(#[from] std::io::Error),

    #[error("database error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

impl StorageError {
    pub fn error_code(&self) -> &'static str {
        match self {
            Self::KeyringUnavailable(_) => "keyring_unavailable",
            Self::KeyringWriteFailed(_) => "keyring_write_failed",
            Self::InvalidKeyMaterial(_) => "invalid_key_material",
            Self::CryptoRng(_) => "crypto_rng_failed",
            Self::MissingKeyForExistingDatabase(_) => "missing_key",
            Self::CorruptOrWrongKey(_) => "corrupt_or_wrong_key",
            Self::CipherUnavailable(_) => "cipher_unavailable",
            Self::SecurityPragmaFailed { .. } => "security_pragma_failed",
            Self::MigrationFailed { .. } => "migration_failed",
            Self::RoamingMigrationFailed { .. } => "roaming_migration_failed",
            Self::DatabaseInitCleanupFailed { .. } => "database_init_failed",
            Self::NotInitialized(_) => "storage_not_initialized",
            Self::InvalidInput(_) => "invalid_input",
            Self::InvalidStateTransition(_) => "invalid_state_transition",
            Self::NotFound(_) => "not_found",
            Self::SyncIdentityUnavailable(_) => "sync_identity_unavailable",
            Self::SyncConflictError(_) => "sync_conflict_error",
            Self::Io(_) => "io_error",
            Self::Sqlite(_) => "sqlite_error",
        }
    }

    /// Produces a concise, actionable, sanitized error message for the frontend UI without exposing
    /// key material, raw OS credential errors, filesystem paths, or internal SQLite strings.
    pub fn to_user_message(&self) -> String {
        match self {
            Self::KeyringUnavailable(_) => {
                "Unable to access the OS credential store. Unlock your system keyring and retry; Ora did not fall back to plaintext storage."
                    .to_owned()
            }
            Self::KeyringWriteFailed(_) => {
                "Could not save a new encryption key to the OS credential store. Database creation was aborted so no unencrypted data was written."
                    .to_owned()
            }
            Self::InvalidKeyMaterial(_) => {
                "The stored key in the OS credential store does not match the required 256-bit format. Existing database files were left untouched."
                    .to_owned()
            }
            Self::CryptoRng(_) => {
                "OS cryptographic random number generation failed. Encrypted storage setup was aborted."
                    .to_owned()
            }
            Self::MissingKeyForExistingDatabase(_) => {
                "An existing encrypted database (ora.db) was found, but its master key is missing from your OS credential store. Ora stopped cleanly without overwriting your data."
                    .to_owned()
            }
            Self::CorruptOrWrongKey(_) => {
                "Existing database (ora.db) could not be decrypted with the key in your OS credential store or is not a valid SQLCipher vault. Ora preserved the file without overwriting it."
                    .to_owned()
            }
            Self::CipherUnavailable(_) => {
                "SQLCipher encryption verification failed. Storage startup aborted without plaintext fallback."
                    .to_owned()
            }
            Self::SecurityPragmaFailed { pragma, .. } => format!(
                "Encrypted database failed required security hardening ({pragma}). Storage startup aborted cleanly."
            ),
            Self::MigrationFailed { version, .. } => format!(
                "Encrypted database schema migration v{version} failed. Existing data was preserved."
            ),
            Self::RoamingMigrationFailed { .. } => {
                "Migrating the existing Roaming vault to machine-local storage failed. Original database files were preserved untouched."
                    .to_owned()
            }
            Self::DatabaseInitCleanupFailed { init_error, .. } => format!(
                "{} Temporary vault cleanup also could not finish cleanly; check file permissions before retrying.",
                init_error.to_user_message()
            ),
            Self::NotInitialized(_) => {
                "Encrypted local storage is locked or unavailable. Unlock your OS credential store and retry."
                    .to_owned()
            }
            Self::InvalidInput(msg)
            | Self::InvalidStateTransition(msg)
            | Self::SyncConflictError(msg) => msg.clone(),
            Self::NotFound(_) => "The requested promise was not found.".to_owned(),
            Self::SyncIdentityUnavailable(reason) => format!(
                "Device sync identity could not be unlocked from the OS credential store ({reason}); sync mutations are locked to protect log consistency."
            ),
            Self::Io(_) => {
                "Encrypted local storage encountered a filesystem permission or I/O error."
                    .to_owned()
            }
            Self::Sqlite(_) => {
                "Encrypted database operation failed safely without modifying vault integrity."
                    .to_owned()
            }
        }
    }

    /// Produces a sanitized developer diagnostic summary suitable for stderr logs without ever
    /// exposing secret key bytes, raw credential payloads, or sensitive user text.
    pub fn to_diagnostic_summary(&self) -> String {
        let code = self.error_code();
        match self {
            Self::KeyringUnavailable(kind)
            | Self::KeyringWriteFailed(kind)
            | Self::InvalidKeyMaterial(kind)
            | Self::CryptoRng(kind)
            | Self::CipherUnavailable(kind)
            | Self::NotInitialized(kind)
            | Self::SyncIdentityUnavailable(kind) => format!("{code}: {kind}"),
            Self::MissingKeyForExistingDatabase(path) | Self::CorruptOrWrongKey(path) => {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or("ora.db");
                format!("{code}: file={name}")
            }
            Self::SecurityPragmaFailed { pragma, reason } => {
                format!("{code}: pragma={pragma} detail={reason}")
            }
            Self::MigrationFailed { version, .. } => format!("{code}: version={version}"),
            Self::RoamingMigrationFailed { reason } => format!("{code}: {reason}"),
            Self::DatabaseInitCleanupFailed {
                init_error,
                cleanup_detail,
            } => format!(
                "{code}: init=({}) cleanup=({cleanup_detail})",
                init_error.to_diagnostic_summary()
            ),
            Self::InvalidInput(msg)
            | Self::InvalidStateTransition(msg)
            | Self::SyncConflictError(msg) => {
                format!("{code}: {msg}")
            }
            Self::NotFound(_) => format!("{code}: missing record"),
            Self::Io(err) => format!("{code}: io_kind={:?}", err.kind()),
            Self::Sqlite(err) => match err {
                rusqlite::Error::SqliteFailure(ffi_err, _) => {
                    format!(
                        "{code}: sqlite_code={:?} extended={}",
                        ffi_err.code, ffi_err.extended_code
                    )
                }
                other => format!("{code}: sqlite_variant={}", sqlite_variant_name(other)),
            },
        }
    }
}

fn sqlite_variant_name(err: &rusqlite::Error) -> &'static str {
    match err {
        rusqlite::Error::QueryReturnedNoRows => "QueryReturnedNoRows",
        rusqlite::Error::QueryReturnedMoreThanOneRow => "QueryReturnedMoreThanOneRow",
        rusqlite::Error::InvalidPath(_) => "InvalidPath",
        rusqlite::Error::FromSqlConversionFailure(..) => "FromSqlConversionFailure",
        rusqlite::Error::ToSqlConversionFailure(_) => "ToSqlConversionFailure",
        rusqlite::Error::InvalidColumnName(_) => "InvalidColumnName",
        _ => "OtherSqliteError",
    }
}

/// Truthful non-sensitive storage status exposed to the React shell.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageStatus {
    pub ready: bool,
    pub encrypted: bool,
    pub cipher_version: Option<String>,
    pub journal_mode: Option<String>,
    pub keyring_backend: &'static str,
    pub db_filename: &'static str,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
}

impl StorageStatus {
    pub fn ready(
        cipher_version: String,
        journal_mode: String,
        keyring_backend: &'static str,
    ) -> Self {
        Self {
            ready: true,
            encrypted: true,
            cipher_version: Some(cipher_version),
            journal_mode: Some(journal_mode),
            keyring_backend,
            db_filename: "ora.db",
            error_code: None,
            error_message: None,
        }
    }

    pub fn failed(err: &StorageError, keyring_backend: &'static str) -> Self {
        Self {
            ready: false,
            encrypted: false,
            cipher_version: None,
            journal_mode: None,
            keyring_backend,
            db_filename: "ora.db",
            error_code: Some(err.error_code().to_owned()),
            error_message: Some(err.to_user_message()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn user_messages_and_diagnostics_never_leak_paths_or_raw_sql_text() {
        let secret_path = PathBuf::from("/home/alice/.local/share/ai.projectora.oratray/ora.db");
        let missing = StorageError::MissingKeyForExistingDatabase(secret_path.clone());
        assert!(!missing.to_user_message().contains("/home/alice"));
        assert!(!missing.to_diagnostic_summary().contains("/home/alice"));

        let io_err = StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::PermissionDenied,
            "failed on C:\\Users\\Alice\\secret\\ora.db",
        ));
        assert!(!io_err.to_user_message().contains("Alice"));
        assert!(!io_err.to_diagnostic_summary().contains("Alice"));
        assert!(io_err.to_diagnostic_summary().contains("PermissionDenied"));

        let sql_err = StorageError::Sqlite(rusqlite::Error::InvalidColumnName(
            "secret_promise_column".to_owned(),
        ));
        assert!(!sql_err.to_user_message().contains("secret_promise_column"));
        assert!(
            !sql_err
                .to_diagnostic_summary()
                .contains("secret_promise_column")
        );
    }
}
