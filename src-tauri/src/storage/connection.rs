use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

use crate::platform::{ensure_private_dir, ensure_private_file};

use super::error::StorageError;
use super::key_provider::{KeyProvider, MasterKey};
use super::migrations;

pub const DB_FILENAME: &str = "ora.db";
const BUSY_TIMEOUT_MS: u64 = 5_000;
const SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

#[derive(Debug)]
pub struct OpenDatabaseResult {
    pub conn: Connection,
    pub cipher_version: String,
    pub journal_mode: String,
    pub memory_security_enabled: bool,
    pub temp_store_memory: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedConnectionPragmas {
    pub cipher_version: String,
    pub journal_mode: String,
    pub memory_security_enabled: bool,
    pub temp_store: i64,
}

/// Migrates a legacy Windows Roaming (`%APPDATA%`) encrypted vault to Local (`%LOCALAPPDATA%`)
/// atomically and recoverably when the Local vault does not yet exist.
///
/// - No-op when `roaming_dir == local_dir` (e.g., Linux), when destination `ora.db` already
///   exists, or when no legacy Roaming `ora.db` exists.
/// - Preserves source legacy files untouched (`ora.db`, `-wal`, `-shm`) rather than deleting them
///   before destination verification.
/// - Never creates an empty destination `ora.db` if key lookup or decryption fails.
pub fn migrate_legacy_roaming_vault_if_needed(
    roaming_dir: &Path,
    local_dir: &Path,
    key_provider: &dyn KeyProvider,
) -> Result<(), StorageError> {
    if roaming_dir == local_dir {
        return Ok(());
    }

    let local_db = local_dir.join(DB_FILENAME);
    if local_db.try_exists()? {
        return Ok(());
    }

    let roaming_db = roaming_dir.join(DB_FILENAME);
    if !roaming_db.try_exists()? {
        return Ok(());
    }

    let meta = fs::metadata(&roaming_db)?;
    if meta.len() == 0 {
        return Err(StorageError::CorruptOrWrongKey(roaming_db));
    }

    // Fail closed if keyring is locked or missing its master key before touching destination files.
    let key = key_provider
        .get_key()?
        .ok_or_else(|| StorageError::MissingKeyForExistingDatabase(roaming_db.clone()))?;

    ensure_private_dir(local_dir)?;

    let stage_db = local_dir.join("ora.db.migrating");
    let _ = remove_db_family_artifacts(&stage_db);

    let copy_stage = (|| -> Result<(), StorageError> {
        fs::copy(&roaming_db, &stage_db)?;
        ensure_private_file(&stage_db)?;
        for suffix in SIDECAR_SUFFIXES {
            let src_sidecar = sidecar_path(&roaming_db, suffix);
            if src_sidecar.try_exists()? {
                let dst_sidecar = sidecar_path(&stage_db, suffix);
                fs::copy(&src_sidecar, &dst_sidecar)?;
                ensure_private_file(&dst_sidecar)?;
            }
        }

        let mut conn_opt = Some(Connection::open_with_flags(
            &stage_db,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )?);

        let verify_res = {
            let conn = conn_opt.as_ref().expect("connection present");
            (|| -> Result<(), StorageError> {
                let _ = unlock_and_verify_connection(conn, &stage_db, &key)?;
                let quick_check: String = conn.query_row("PRAGMA quick_check", [], |r| r.get(0))?;
                if !quick_check.eq_ignore_ascii_case("ok") {
                    return Err(StorageError::CorruptOrWrongKey(roaming_db.clone()));
                }
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                Ok(())
            })()
        };

        if let Some(conn) = conn_opt.take()
            && let Err((remaining_conn, _)) = conn.close()
        {
            drop(remaining_conn);
        }

        verify_res?;
        for suffix in SIDECAR_SUFFIXES {
            let sidecar = sidecar_path(&stage_db, suffix);
            if sidecar.try_exists()? {
                fs::remove_file(sidecar)?;
            }
        }
        ensure_private_file(&stage_db)?;
        fs::rename(&stage_db, &local_db)?;
        harden_db_permissions(&local_db)?;
        Ok(())
    })();

    if let Err(err) = copy_stage {
        let _ = remove_db_family_artifacts(&stage_db);
        if matches!(err, StorageError::CorruptOrWrongKey(_)) {
            return Err(StorageError::CorruptOrWrongKey(roaming_db));
        }
        return Err(match err {
            e @ (StorageError::MissingKeyForExistingDatabase(_)
            | StorageError::KeyringUnavailable(_)
            | StorageError::InvalidKeyMaterial(_)) => e,
            other => StorageError::RoamingMigrationFailed {
                reason: other.error_code().to_owned(),
            },
        });
    }

    Ok(())
}

/// Implements strict fail-closed initialization across all key/database combinations (Cases A–F):
/// - A: DB missing + key missing -> generate 256-bit key, persist to keyring first, then create DB.
/// - B: DB exists + key exists -> unlock, verify SQLCipher & `sqlite_master`, run migrations.
/// - C: DB exists + key missing -> FAIL CLOSED without touching `ora.db` or writing a new key.
/// - D: Keyring locked/unavailable -> abort cleanly without plaintext fallback or keyfile creation.
/// - E: DB exists + decryption fails -> preserve original `ora.db`, fail closed.
/// - F: Key exists + DB missing -> reuse existing key to create and initialize encrypted DB.
pub fn open_or_initialize_encrypted_db(
    db_path: &Path,
    key_provider: &dyn KeyProvider,
) -> Result<OpenDatabaseResult, StorageError> {
    let parent = db_path.parent().ok_or_else(|| {
        StorageError::Io(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "database path has no parent directory",
        ))
    })?;

    // Check keyring BEFORE creating directories/files when key access fails (Case D).
    let maybe_key = key_provider.get_key()?;
    let db_exists = db_path.try_exists()?;

    match (db_exists, maybe_key) {
        // Case C: Existing encrypted DB with missing key -> FAIL CLOSED.
        (true, None) => Err(StorageError::MissingKeyForExistingDatabase(
            db_path.to_path_buf(),
        )),

        // Case B / E: Existing DB with existing key -> never recreate or overwrite.
        (true, Some(existing_key)) => open_existing_encrypted_db(db_path, parent, &existing_key),

        // Case A: First-run -> generate random key and persist to keyring BEFORE creating DB file.
        (false, None) => {
            ensure_private_dir(parent)?;
            let new_key = MasterKey::generate()?;
            key_provider.set_key(&new_key)?;
            create_fresh_encrypted_db(db_path, &new_key)
        }

        // Case F: Existing key in keyring, DB absent -> reuse existing key safely.
        (false, Some(existing_key)) => {
            ensure_private_dir(parent)?;
            create_fresh_encrypted_db(db_path, &existing_key)
        }
    }
}

fn open_existing_encrypted_db(
    db_path: &Path,
    parent: &Path,
    key: &MasterKey,
) -> Result<OpenDatabaseResult, StorageError> {
    ensure_private_dir(parent)?;

    let meta = fs::metadata(db_path)?;
    if meta.len() == 0 {
        return Err(StorageError::CorruptOrWrongKey(db_path.to_path_buf()));
    }

    // Harden existing DB and any leftover sidecars prior to opening, then re-harden after WAL/migrations.
    harden_db_permissions(db_path)?;

    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let mut conn = Connection::open_with_flags(db_path, flags)?;
    let verified = unlock_and_verify_connection(&conn, db_path, key)?;

    migrations::apply_migrations(&mut conn)?;
    harden_db_permissions(db_path)?;

    Ok(OpenDatabaseResult {
        conn,
        cipher_version: verified.cipher_version,
        journal_mode: verified.journal_mode,
        memory_security_enabled: verified.memory_security_enabled,
        temp_store_memory: verified.temp_store == 2,
    })
}

fn create_fresh_encrypted_db(
    db_path: &Path,
    key: &MasterKey,
) -> Result<OpenDatabaseResult, StorageError> {
    create_fresh_encrypted_db_with(db_path, key, |conn| {
        migrations::apply_migrations(conn).map(|_| ())
    })
}

pub(crate) fn create_fresh_encrypted_db_with<F>(
    db_path: &Path,
    key: &MasterKey,
    initializer: F,
) -> Result<OpenDatabaseResult, StorageError>
where
    F: FnOnce(&mut Connection) -> Result<(), StorageError>,
{
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NO_MUTEX;

    let mut conn_opt = Some(Connection::open_with_flags(db_path, flags)?);

    let setup: Result<VerifiedConnectionPragmas, StorageError> = {
        let conn = conn_opt.as_mut().expect("connection present");
        (|| {
            ensure_private_file(db_path)?;
            let verified = unlock_and_verify_connection(conn, db_path, key)?;
            harden_db_permissions(db_path)?;
            initializer(conn)?;
            harden_db_permissions(db_path)?;
            Ok(verified)
        })()
    };

    match setup {
        Ok(verified) => Ok(OpenDatabaseResult {
            conn: conn_opt.take().expect("connection present"),
            cipher_version: verified.cipher_version,
            journal_mode: verified.journal_mode,
            memory_security_enabled: verified.memory_security_enabled,
            temp_store_memory: verified.temp_store == 2,
        }),
        Err(init_err) => {
            // Release all SQLite statements and close the handle BEFORE deleting files (required on Windows).
            if let Some(conn) = conn_opt.take()
                && let Err((remaining_conn, _)) = conn.close()
            {
                drop(remaining_conn);
            }

            if let Err(cleanup_err) = remove_db_family_artifacts(db_path) {
                return Err(StorageError::DatabaseInitCleanupFailed {
                    init_error: Box::new(init_err),
                    cleanup_detail: format!("io_kind={:?}", cleanup_err.kind()),
                });
            }

            Err(init_err)
        }
    }
}

pub fn unlock_and_verify_connection(
    conn: &Connection,
    db_path: &Path,
    key: &MasterKey,
) -> Result<VerifiedConnectionPragmas, StorageError> {
    conn.busy_timeout(Duration::from_millis(BUSY_TIMEOUT_MS))?;

    // Apply SQLCipher raw 256-bit key strictly via C API before touching schema/pragmas.
    let key_spec = key.to_sqlcipher_raw_key_spec();
    conn.key(None::<&str>, &*key_spec, false)?;
    drop(key_spec);

    // Verify SQLCipher codec is active (`PRAGMA cipher_version` returns None/err on plain SQLite).
    let cipher_version: Option<String> = conn
        .pragma_query_value(None, "cipher_version", |row| row.get::<_, String>(0))
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());

    let Some(cipher_version) = cipher_version else {
        return Err(StorageError::CipherUnavailable(
            "empty_cipher_version".to_owned(),
        ));
    };

    // Enable memory sanitization & in-memory temp storage immediately after applying the key
    // and verifying SQLCipher, prior to decryption checks, migrations, or user queries.
    conn.pragma_update(None, "cipher_memory_security", "ON")
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "cipher_memory_security",
            reason: "update_failed".to_owned(),
        })?;
    conn.pragma_update(None, "temp_store", "MEMORY")
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "temp_store",
            reason: "update_failed".to_owned(),
        })?;

    // Immediately verify decryption & HMAC integrity before inspecting security read-backs or running migrations.
    let _master_count: i64 = conn
        .query_row("SELECT count(*) FROM sqlite_master", [], |row| row.get(0))
        .map_err(|_| StorageError::CorruptOrWrongKey(db_path.to_path_buf()))?;

    // Confirm both memory protections are genuinely active on this connection.
    let mem_sec_raw: String = conn
        .pragma_query_value(None, "cipher_memory_security", |row| {
            row.get::<_, String>(0)
        })
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "cipher_memory_security",
            reason: "query_failed".to_owned(),
        })?;
    let memory_security_enabled = matches!(
        mem_sec_raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true"
    );
    if !memory_security_enabled {
        return Err(StorageError::SecurityPragmaFailed {
            pragma: "cipher_memory_security",
            reason: "disabled".to_owned(),
        });
    }

    let temp_store: i64 = conn
        .pragma_query_value(None, "temp_store", |row| row.get::<_, i64>(0))
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "temp_store",
            reason: "query_failed".to_owned(),
        })?;
    if temp_store != 2 {
        return Err(StorageError::SecurityPragmaFailed {
            pragma: "temp_store",
            reason: format!("unexpected_mode_{temp_store}"),
        });
    }

    conn.pragma_update(None, "foreign_keys", "ON")?;
    conn.pragma_update(None, "busy_timeout", BUSY_TIMEOUT_MS as i64)?;
    conn.pragma_update(None, "secure_delete", "ON")?;

    conn.pragma_update(None, "journal_mode", "WAL")
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "journal_mode",
            reason: "update_failed".to_owned(),
        })?;

    let journal_mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))
        .map(|mode| mode.trim().to_ascii_lowercase())
        .map_err(|_| StorageError::SecurityPragmaFailed {
            pragma: "journal_mode",
            reason: "query_failed".to_owned(),
        })?;

    if journal_mode != "wal" {
        return Err(StorageError::SecurityPragmaFailed {
            pragma: "journal_mode",
            reason: format!("unexpected_mode_{journal_mode}"),
        });
    }

    Ok(VerifiedConnectionPragmas {
        cipher_version,
        journal_mode,
        memory_security_enabled,
        temp_store,
    })
}

/// Inspects active security-critical PRAGMAs on an already-opened connection.
pub fn inspect_connection_security_pragmas(
    conn: &Connection,
) -> Result<VerifiedConnectionPragmas, StorageError> {
    let cipher_version: String = conn
        .pragma_query_value(None, "cipher_version", |row| row.get::<_, String>(0))?
        .trim()
        .to_owned();
    let mem_sec_raw: String = conn.pragma_query_value(None, "cipher_memory_security", |row| {
        row.get::<_, String>(0)
    })?;
    let memory_security_enabled = matches!(
        mem_sec_raw.trim().to_ascii_lowercase().as_str(),
        "1" | "on" | "true"
    );
    let temp_store: i64 =
        conn.pragma_query_value(None, "temp_store", |row| row.get::<_, i64>(0))?;
    let journal_mode: String = conn
        .pragma_query_value(None, "journal_mode", |row| row.get::<_, String>(0))?
        .trim()
        .to_ascii_lowercase();

    Ok(VerifiedConnectionPragmas {
        cipher_version,
        journal_mode,
        memory_security_enabled,
        temp_store,
    })
}

pub fn harden_db_permissions(db_path: &Path) -> Result<(), StorageError> {
    if let Some(parent) = db_path.parent() {
        ensure_private_dir(parent)?;
    }
    ensure_private_file(db_path)?;
    harden_sidecars_if_present(db_path)
}

pub fn harden_sidecars_if_present(db_path: &Path) -> Result<(), StorageError> {
    for suffix in SIDECAR_SUFFIXES {
        let sidecar = sidecar_path(db_path, suffix);
        ensure_private_file(&sidecar)?;
    }
    Ok(())
}

pub(crate) fn sidecar_path(db_path: &Path, suffix: &str) -> PathBuf {
    let mut os = db_path.as_os_str().to_os_string();
    os.push(suffix);
    PathBuf::from(os)
}

fn remove_db_family_artifacts(db_path: &Path) -> std::io::Result<()> {
    if db_path.try_exists()? {
        fs::remove_file(db_path)?;
    }
    for suffix in SIDECAR_SUFFIXES {
        let sidecar = sidecar_path(db_path, suffix);
        if sidecar.try_exists()? {
            fs::remove_file(sidecar)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use rusqlite::{Connection, OpenFlags};
    use tempfile::TempDir;

    use super::*;

    #[test]
    fn wal_enforcement_rejects_in_memory_non_wal_journal_mode() {
        let conn = Connection::open_in_memory().expect("in-memory sqlite open");
        let key = MasterKey::generate().unwrap();
        let err = unlock_and_verify_connection(&conn, Path::new(":memory:"), &key).unwrap_err();
        assert!(matches!(
            err,
            StorageError::SecurityPragmaFailed {
                pragma: "journal_mode",
                ..
            }
        ));
    }

    #[test]
    fn failed_fresh_init_releases_handles_before_cleanup_and_allows_subsequent_clean_init() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(DB_FILENAME);
        let key = MasterKey::generate().unwrap();

        let err = create_fresh_encrypted_db_with(&path, &key, |conn| {
            // Force a real write so WAL/SHM artifacts exist while connection is open, then fail.
            conn.execute_batch("CREATE TABLE temp_abort_check (id INTEGER PRIMARY KEY);")?;
            assert!(path.exists());
            Err(StorageError::MigrationFailed {
                version: 99,
                reason: "simulated_init_failure".to_owned(),
            })
        })
        .unwrap_err();

        assert!(matches!(
            err,
            StorageError::MigrationFailed { version: 99, .. }
        ));
        assert!(
            !path.exists(),
            "failed fresh DB must be removed after closing handle"
        );
        assert!(!sidecar_path(&path, "-wal").exists());
        assert!(!sidecar_path(&path, "-shm").exists());

        // Subsequent clean initialization can proceed cleanly with the same key (Case F).
        let reopened = create_fresh_encrypted_db(&path, &key).unwrap();
        assert_eq!(reopened.journal_mode, "wal");
        assert!(reopened.memory_security_enabled);
        assert!(reopened.temp_store_memory);
    }

    #[test]
    fn failed_cleanup_preserves_original_error_in_structured_error() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join(DB_FILENAME);
        let key = MasterKey::generate().unwrap();

        let err = create_fresh_encrypted_db_with(&path, &key, |_conn| {
            // On Linux, replacing parent permissions with read-only causes unlink to fail cleanly.
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o500)).unwrap();
            }
            Err(StorageError::MigrationFailed {
                version: 42,
                reason: "simulated_original_failure".to_owned(),
            })
        })
        .unwrap_err();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700));
            assert!(matches!(
                err,
                StorageError::DatabaseInitCleanupFailed { ref init_error, .. }
                    if matches!(**init_error, StorageError::MigrationFailed { version: 42, .. })
            ));
            assert_eq!(err.error_code(), "database_init_failed");
        }
        #[cfg(not(unix))]
        let _ = err;
    }

    #[test]
    fn legacy_roaming_vault_migrates_atomically_with_wal_while_preserving_source() {
        let roaming_dir = TempDir::new().unwrap();
        let local_dir = TempDir::new().unwrap();
        let key_provider = crate::storage::MemoryKeyProvider::empty();

        // Populate a legacy vault with an un-checkpointed WAL transaction (second read-only
        // handle prevents SQLite from truncating `-wal` when writer commits/closes).
        let legacy_path = roaming_dir.path().join(DB_FILENAME);
        let expected_id = {
            let mut opened = open_or_initialize_encrypted_db(&legacy_path, &key_provider).unwrap();
            opened
                .conn
                .execute_batch("PRAGMA wal_autocheckpoint = 0;")
                .unwrap();

            let reader_hold = Connection::open_with_flags(
                &legacy_path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
            .unwrap();
            let key = key_provider.current_key().unwrap();
            let _ = unlock_and_verify_connection(&reader_hold, &legacy_path, &key).unwrap();

            let created = crate::storage::repository::create_promise(
                &mut opened.conn,
                crate::domain::CreatePromiseInput {
                    action_text: "Legacy Roaming commitment".to_owned(),
                    counterparty: Some("Meera".to_owned()),
                    owner: None,
                    raw_input: None,
                    source_type: None,
                    source_ref: None,
                    due_at_ms: None,
                    due_timezone: None,
                    due_confidence: None,
                },
            )
            .unwrap();

            assert!(sidecar_path(&legacy_path, "-wal").exists());
            drop(opened);
            drop(reader_hold);
            created.id
        };

        let legacy_snapshot = fs::read(&legacy_path).unwrap();

        // 1. Locked keyring aborts migration without creating any destination file.
        key_provider.set_locked(true);
        let locked_err = migrate_legacy_roaming_vault_if_needed(
            roaming_dir.path(),
            local_dir.path(),
            &key_provider,
        )
        .unwrap_err();
        assert!(matches!(locked_err, StorageError::KeyringUnavailable(_)));
        assert!(!local_dir.path().join(DB_FILENAME).exists());
        key_provider.set_locked(false);

        // 2. Missing key aborts migration without creating empty destination DB.
        let saved_key = key_provider.current_key().unwrap();
        key_provider.clear_key();
        let missing_err = migrate_legacy_roaming_vault_if_needed(
            roaming_dir.path(),
            local_dir.path(),
            &key_provider,
        )
        .unwrap_err();
        assert!(matches!(
            missing_err,
            StorageError::MissingKeyForExistingDatabase(_)
        ));
        assert!(!local_dir.path().join(DB_FILENAME).exists());

        // 3. Valid key migrates atomically and preserves source Roaming DB byte-for-byte.
        key_provider.set_key(&saved_key).unwrap();
        migrate_legacy_roaming_vault_if_needed(roaming_dir.path(), local_dir.path(), &key_provider)
            .unwrap();

        let local_path = local_dir.path().join(DB_FILENAME);
        assert!(local_path.exists());
        assert!(!local_dir.path().join("ora.db.migrating").exists());
        assert_eq!(fs::read(&legacy_path).unwrap(), legacy_snapshot);

        // Unkeyed read on migrated DB still fails.
        let unkeyed =
            Connection::open_with_flags(&local_path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        assert!(
            unkeyed
                .query_row("SELECT count(*) FROM sqlite_master", [], |r| r
                    .get::<_, i64>(0))
                .is_err()
        );
        drop(unkeyed);

        let opened_local = open_or_initialize_encrypted_db(&local_path, &key_provider).unwrap();
        let migrated_row =
            crate::storage::repository::get_promise(&opened_local.conn, &expected_id).unwrap();
        assert_eq!(migrated_row.action_text, "Legacy Roaming commitment");
        assert!(opened_local.memory_security_enabled);
        assert!(opened_local.temp_store_memory);
    }
}
