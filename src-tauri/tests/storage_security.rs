use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::thread;

use rusqlite::{Connection, OpenFlags};
use tempfile::TempDir;
use uuid::Uuid;

use ora_tray_lib::domain::{
    CreatePromiseInput, DueConfidence, ListPromisesQuery, PromiseOwner, PromiseStatus, SourceType,
    UpdatePromiseInput,
};
use ora_tray_lib::services::PromiseService;
use ora_tray_lib::storage::connection::DB_FILENAME;
use ora_tray_lib::storage::{
    KeyProvider, MasterKey, MemoryKeyProvider, OsKeyringProvider, StorageError, StorageService,
    repository,
};

fn db_path(dir: &TempDir) -> std::path::PathBuf {
    dir.path().join(DB_FILENAME)
}

fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && haystack.windows(needle.len()).any(|w| w == needle)
}

#[allow(dead_code)]
struct TestKeyringCleanup {
    provider: OsKeyringProvider,
}

impl Drop for TestKeyringCleanup {
    fn drop(&mut self) {
        let _ = self.provider.delete_entry();
    }
}

#[test]
fn case_a_first_run_generates_and_persists_key_before_creating_encrypted_db() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);

    // 1. If persisting the generated key fails, ora.db MUST NOT be created.
    let failing_provider = Arc::new(MemoryKeyProvider::empty());
    failing_provider.set_fail_writes(true);
    let err = StorageService::open_strict(path.clone(), failing_provider.clone())
        .err()
        .expect("keyring write failure must abort storage setup");
    assert!(matches!(err, StorageError::KeyringWriteFailed(_)));
    assert!(
        !path.exists(),
        "database file must not be created if keyring persistence failed"
    );

    // 2. Normal first-run persists a random 256-bit key first and initializes SQLCipher DB.
    let provider = Arc::new(MemoryKeyProvider::empty());
    let storage = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
    let status = storage.status();
    assert!(status.ready);
    assert!(status.encrypted);
    assert!(status.cipher_version.is_some());
    assert_eq!(provider.write_count(), 1);
    let key1 = provider.current_key().expect("key persisted in provider");

    // Verify independent first-run generates a distinct random key.
    let dir2 = TempDir::new().unwrap();
    let provider2 = Arc::new(MemoryKeyProvider::empty());
    let _storage2 = StorageService::open_strict(db_path(&dir2), provider2.clone()).unwrap();
    let key2 = provider2.current_key().unwrap();
    assert_ne!(key1, key2);

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        let dir_mode = fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);
    }
}

#[test]
fn ciphertext_at_rest_cannot_open_without_key_or_with_wrong_key_and_preserves_wal() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());

    let secret_action = "CONFIDENTIAL_DELIVERABLE_QUARTERLY_DECK_XYZ987";
    let secret_person = "SUPERSECRET_COUNTERPARTY_AARAV";

    {
        let storage = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
        storage
            .with_connection(|conn| {
                // Keep WAL frames un-checkpointed right after insert to test WAL encryption on disk.
                let created = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: secret_action.to_owned(),
                        counterparty: Some(secret_person.to_owned()),
                        owner: None,
                        raw_input: Some(format!("{secret_action} for {secret_person}")),
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: Some(1_800_000_000_000),
                        due_timezone: Some("Asia/Kolkata".to_owned()),
                        due_confidence: None,
                    },
                )?;
                assert_eq!(created.status, PromiseStatus::Open);

                // Inspect on-disk WAL while transaction data lives in `-wal` before connection close.
                let wal_path = Path::new(&format!("{}-wal", path.display())).to_path_buf();
                assert!(wal_path.exists(), "WAL file should exist after write");
                let wal_bytes = fs::read(&wal_path).unwrap();
                assert!(
                    !contains_subslice(&wal_bytes, secret_action.as_bytes()),
                    "plaintext action leaked in WAL file"
                );
                assert!(
                    !contains_subslice(&wal_bytes, secret_person.as_bytes()),
                    "plaintext counterparty leaked in WAL file"
                );

                #[cfg(target_os = "linux")]
                {
                    use std::os::unix::fs::PermissionsExt;
                    let wal_mode = fs::metadata(&wal_path).unwrap().permissions().mode() & 0o777;
                    assert_eq!(wal_mode, 0o600);
                }

                Ok(())
            })
            .unwrap();
    }

    // Main DB header must NOT start with plaintext SQLite magic bytes and must NOT contain plaintext text.
    let db_bytes = fs::read(&path).unwrap();
    assert!(!db_bytes.starts_with(b"SQLite format 3\0"));
    assert!(!contains_subslice(&db_bytes, secret_action.as_bytes()));
    assert!(!contains_subslice(&db_bytes, secret_person.as_bytes()));

    // Opening with rusqlite WITHOUT any key must fail cleanly.
    let unkeyed = Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
    assert!(
        unkeyed
            .query_row("SELECT count(*) FROM sqlite_master", [], |r| r
                .get::<_, i64>(0))
            .is_err()
    );
    drop(unkeyed);

    // Opening with an INCORRECT key must fail closed and NEVER overwrite ora.db bytes.
    let snapshot_before = fs::read(&path).unwrap();
    let wrong_provider = Arc::new(MemoryKeyProvider::with_key(MasterKey::generate().unwrap()));
    let wrong_err = StorageService::open_strict(path.clone(), wrong_provider)
        .err()
        .expect("wrong key must fail decryption");
    assert!(matches!(wrong_err, StorageError::CorruptOrWrongKey(_)));
    assert_eq!(fs::read(&path).unwrap(), snapshot_before);

    // Reopening with the CORRECT key succeeds and preserves persisted rows.
    let reopened = StorageService::open_strict(path, provider).unwrap();
    reopened
        .with_connection(|conn| {
            let list = repository::list_promises(conn, ListPromisesQuery { status: None })?;
            assert_eq!(list.len(), 1);
            assert_eq!(list[0].action_text, secret_action);
            assert_eq!(list[0].counterparty.as_deref(), Some(secret_person));
            Ok(())
        })
        .unwrap();
}

#[test]
fn cases_c_d_e_f_fail_closed_without_overwriting_existing_database() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());

    let id = {
        let storage = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
        storage
            .with_connection(|conn| {
                let p = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Survive recovery errors".to_owned(),
                        counterparty: None,
                        owner: None,
                        raw_input: None,
                        source_type: None,
                        source_ref: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                    },
                )?;
                Ok(p.id)
            })
            .unwrap()
    };

    let saved_key = provider.current_key().unwrap();
    let db_snapshot = fs::read(&path).unwrap();

    // Case D: Keyring locked/unavailable -> abort without fallback or keyfile creation.
    provider.set_locked(true);
    let locked_err = StorageService::open_strict(path.clone(), provider.clone())
        .err()
        .expect("locked keyring must abort");
    assert!(matches!(locked_err, StorageError::KeyringUnavailable(_)));
    assert_eq!(fs::read(&path).unwrap(), db_snapshot);
    provider.set_locked(false);

    // Case C: Existing encrypted DB + missing key -> fail closed, never generate replacement key.
    let writes_before = provider.write_count();
    provider.clear_key();
    let missing_err = StorageService::open_strict(path.clone(), provider.clone())
        .err()
        .expect("missing key with existing DB must fail closed");
    assert!(matches!(
        missing_err,
        StorageError::MissingKeyForExistingDatabase(_)
    ));
    assert_eq!(provider.write_count(), writes_before);
    assert!(provider.current_key().is_none());
    assert_eq!(fs::read(&path).unwrap(), db_snapshot);

    // Case E variant: Key blob in keyring corrupted (wrong length) -> never overwrite DB.
    provider.replace_raw_blob(vec![1, 2, 3]);
    let bad_blob_err = StorageService::open_strict(path.clone(), provider.clone())
        .err()
        .expect("malformed key must fail closed");
    assert!(matches!(bad_blob_err, StorageError::InvalidKeyMaterial(_)));
    assert_eq!(fs::read(&path).unwrap(), db_snapshot);

    // Restore valid key -> Case B recovers original encrypted row seamlessly.
    provider.set_key(&saved_key).unwrap();
    let recovered = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
    recovered
        .with_connection(|conn| {
            let p = repository::get_promise(conn, &id)?;
            assert_eq!(p.action_text, "Survive recovery errors");
            Ok(())
        })
        .unwrap();
    drop(recovered);

    // Case E variant 2: Pre-existing plaintext/corrupt non-empty file must never be overwritten.
    let corrupt_dir = TempDir::new().unwrap();
    let corrupt_path = db_path(&corrupt_dir);
    let sentinel = b"corrupt-non-sqlcipher-data".to_vec();
    fs::write(&corrupt_path, &sentinel).unwrap();
    let corrupt_provider = Arc::new(MemoryKeyProvider::with_key(MasterKey::generate().unwrap()));
    let err = StorageService::open_strict(corrupt_path.clone(), corrupt_provider)
        .err()
        .expect("non-decryptable existing file must fail closed");
    assert!(matches!(err, StorageError::CorruptOrWrongKey(_)));
    assert_eq!(fs::read(&corrupt_path).unwrap(), sentinel);

    // Case F: Key exists in keyring, DB absent -> reuses existing key instead of overwriting it.
    let fresh_dir = TempDir::new().unwrap();
    let fresh_path = db_path(&fresh_dir);
    let existing_key = MasterKey::generate().unwrap();
    let reuse_provider = Arc::new(MemoryKeyProvider::with_key(existing_key.clone()));
    let writes_initial = reuse_provider.write_count();
    let _reused = StorageService::open_strict(fresh_path, reuse_provider.clone()).unwrap();
    assert_eq!(reuse_provider.write_count(), writes_initial);
    assert_eq!(reuse_provider.current_key().unwrap(), existing_key);
}

#[test]
fn crud_sorting_snooze_rule_and_input_validation_persist_across_reopen() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());

    let (id_earlier, id_later, id_undated, id_cancelled);

    {
        let storage = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
        let (p_early, p_late, p_undated, p_cancel) = storage
            .with_connection(|conn| {
                let p_undated = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Undated raw capture".to_owned(),
                        counterparty: None,
                        owner: None,
                        raw_input: Some("Undated raw capture".to_owned()),
                        source_type: Some(SourceType::QuickCapture),
                        source_ref: None,
                        due_at_ms: Some(1_700_000_000_000),
                        due_timezone: Some("Asia/Kolkata".to_owned()),
                        due_confidence: None,
                    },
                )?;
                // Verify quick capture without manual due date clears due_at_ms cleanly when omitted,
                // whereas undated explicitly created below stays undated:
                let p_undated_real = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Clean inbox later".to_owned(),
                        counterparty: Some("  ".to_owned()),
                        owner: None,
                        raw_input: Some("Clean inbox later".to_owned()),
                        source_type: Some(SourceType::QuickCapture),
                        source_ref: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                    },
                )?;
                assert_eq!(p_undated_real.counterparty, None);
                assert_eq!(p_undated_real.due_confidence, DueConfidence::None);
                // Check Uuid parses strictly as UUIDv7
                assert_eq!(
                    Uuid::parse_str(&p_undated_real.id)
                        .unwrap()
                        .get_version_num(),
                    7
                );
                let _ = p_undated;

                let p_late = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Send contract".to_owned(),
                        counterparty: Some("Neha".to_owned()),
                        owner: Some(PromiseOwner::Me),
                        raw_input: None,
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: Some(1_900_000_000_000),
                        due_timezone: Some("UTC".to_owned()),
                        due_confidence: None,
                    },
                )?;

                let p_early = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Reply to Aarav".to_owned(),
                        counterparty: Some("Aarav".to_owned()),
                        owner: Some(PromiseOwner::Me),
                        raw_input: None,
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: Some(1_800_000_000_000),
                        due_timezone: Some("Asia/Kolkata".to_owned()),
                        due_confidence: None,
                    },
                )?;

                let p_cancel = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Duplicate task".to_owned(),
                        counterparty: None,
                        owner: None,
                        raw_input: None,
                        source_type: None,
                        source_ref: None,
                        due_at_ms: Some(1_750_000_000_000),
                        due_timezone: None,
                        due_confidence: None,
                    },
                )?;

                // Verify open promise due-date sort: earliest dated first, undated last.
                let open = repository::list_promises(
                    conn,
                    ListPromisesQuery {
                        status: Some(PromiseStatus::Open),
                    },
                )?;
                let actions: Vec<&str> = open.iter().map(|p| p.action_text.as_str()).collect();
                assert_eq!(
                    actions,
                    vec![
                        "Undated raw capture",
                        "Duplicate task",
                        "Reply to Aarav",
                        "Send contract",
                        "Clean inbox later",
                    ]
                );

                // Delete synthetic quick-capture test item with explicit due_at_ms
                repository::delete_promise(conn, &p_undated.id)?;

                // Update promise + snooze domain rule check: snooze keeps status == Open.
                let updated = repository::update_promise(
                    conn,
                    UpdatePromiseInput {
                        id: p_early.id.clone(),
                        action_text: Some("Reply to Aarav with pricing".to_owned()),
                        counterparty: Some(Some("Aarav Mehta".to_owned())),
                        owner: None,
                        due_at_ms: Some(Some(1_810_000_000_000)),
                        due_timezone: None,
                        due_confidence: None,
                        snoozed_until_ms: Some(Some(1_815_000_000_000)),
                    },
                )?;
                assert_eq!(updated.action_text, "Reply to Aarav with pricing");
                assert_eq!(updated.counterparty.as_deref(), Some("Aarav Mehta"));
                assert_eq!(updated.status, PromiseStatus::Open);
                assert_eq!(updated.completed_at_ms, None);
                assert_eq!(updated.snoozed_until_ms, Some(1_815_000_000_000));

                // Complete one promise and cancel another.
                let completed = repository::complete_promise(conn, &p_late.id)?;
                assert_eq!(completed.status, PromiseStatus::Done);
                assert!(completed.completed_at_ms.is_some());

                let cancelled = repository::cancel_promise(conn, &p_cancel.id)?;
                assert_eq!(cancelled.status, PromiseStatus::Cancelled);
                assert_eq!(cancelled.completed_at_ms, None);

                // Validation failures
                assert!(matches!(
                    repository::create_promise(
                        conn,
                        CreatePromiseInput {
                            action_text: "   ".to_owned(),
                            counterparty: None,
                            owner: None,
                            raw_input: None,
                            source_type: None,
                            source_ref: None,
                            due_at_ms: None,
                            due_timezone: None,
                            due_confidence: None,
                        },
                    ),
                    Err(StorageError::InvalidInput(_))
                ));
                assert!(matches!(
                    repository::get_promise(conn, "not-a-valid-uuid"),
                    Err(StorageError::InvalidInput(_))
                ));
                assert!(matches!(
                    repository::get_promise(conn, &Uuid::now_v7().to_string()),
                    Err(StorageError::NotFound(_))
                ));
                assert!(matches!(
                    repository::create_promise(
                        conn,
                        CreatePromiseInput {
                            action_text: "Negative due".to_owned(),
                            counterparty: None,
                            owner: None,
                            raw_input: None,
                            source_type: None,
                            source_ref: None,
                            due_at_ms: Some(-50),
                            due_timezone: None,
                            due_confidence: None,
                        },
                    ),
                    Err(StorageError::InvalidInput(_))
                ));

                Ok((p_early, p_late, p_undated_real, p_cancel))
            })
            .unwrap();

        id_earlier = p_early.id;
        id_later = p_late.id;
        id_undated = p_undated.id;
        id_cancelled = p_cancel.id;
    }

    // Reopen encrypted DB and verify persistence of updates, completion, cancellation, and sort order.
    let reopened = StorageService::open_strict(path, provider).unwrap();
    reopened
        .with_connection(|conn| {
            let open = repository::list_promises(
                conn,
                ListPromisesQuery {
                    status: Some(PromiseStatus::Open),
                },
            )?;
            assert_eq!(open.len(), 2);
            assert_eq!(open[0].id, id_earlier);
            assert_eq!(open[1].id, id_undated);
            assert_eq!(open[0].snoozed_until_ms, Some(1_815_000_000_000));

            let done = repository::list_promises(
                conn,
                ListPromisesQuery {
                    status: Some(PromiseStatus::Done),
                },
            )?;
            assert_eq!(done.len(), 1);
            assert_eq!(done[0].id, id_later);
            assert_eq!(done[0].status, PromiseStatus::Done);
            assert!(done[0].completed_at_ms.is_some());

            let cancelled = repository::list_promises(
                conn,
                ListPromisesQuery {
                    status: Some(PromiseStatus::Cancelled),
                },
            )?;
            assert_eq!(cancelled.len(), 1);
            assert_eq!(cancelled[0].id, id_cancelled);
            assert_eq!(cancelled[0].status, PromiseStatus::Cancelled);

            Ok(())
        })
        .unwrap();
}

#[test]
fn concurrent_reads_writes_and_async_service_operations_are_thread_safe() {
    let dir = TempDir::new().unwrap();
    let provider = Arc::new(MemoryKeyProvider::empty());
    let service = PromiseService::with_provider(db_path(&dir), provider);
    assert!(service.initialize_blocking().ready);

    // Concurrent multi-threaded operations via PromiseService blocking executor.
    let mut handles = Vec::new();
    for worker in 0..8 {
        let svc = service.clone();
        handles.push(thread::spawn(move || {
            tauri::async_runtime::block_on(async move {
                let p = svc
                    .create_promise(CreatePromiseInput {
                        action_text: format!("Concurrent promise {worker}"),
                        counterparty: Some(format!("Person {worker}")),
                        owner: None,
                        raw_input: None,
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: Some(1_800_000_000_000 + i64::from(worker) * 1000),
                        due_timezone: Some("UTC".to_owned()),
                        due_confidence: None,
                    })
                    .await
                    .expect("concurrent create");

                let _all = svc
                    .list_promises(ListPromisesQuery {
                        status: Some(PromiseStatus::Open),
                    })
                    .await
                    .expect("concurrent list");

                if worker % 2 == 0 {
                    svc.complete_promise(p.id)
                        .await
                        .expect("concurrent complete");
                }
            });
        }));
    }

    for handle in handles {
        handle.join().expect("worker panicked");
    }

    let open = tauri::async_runtime::block_on(service.list_promises(ListPromisesQuery {
        status: Some(PromiseStatus::Open),
    }))
    .unwrap();
    let done = tauri::async_runtime::block_on(service.list_promises(ListPromisesQuery {
        status: Some(PromiseStatus::Done),
    }))
    .unwrap();

    assert_eq!(open.len(), 4);
    assert_eq!(done.len(), 4);
}

#[test]
#[cfg(target_os = "linux")]
fn isolated_linux_secret_service_roundtrip_does_not_touch_production_entry() {
    let unique_id = Uuid::now_v7().to_string();
    let provider = OsKeyringProvider::with_identity(
        "ai.projectora.oratray.test",
        format!("test-master-key-{unique_id}"),
    );
    let _cleanup = TestKeyringCleanup {
        provider: provider.clone(),
    };

    // Ensure clean starting state for this unique test identity.
    provider.delete_entry().unwrap();

    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let arc_provider: Arc<dyn KeyProvider> = Arc::new(provider.clone());

    let created_id = {
        let storage = StorageService::open_strict(path.clone(), arc_provider.clone())
            .expect("Linux Secret Service must be reachable and unlocked in this desktop session");
        storage
            .with_connection(|conn| {
                let p = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Secret Service persisted promise".to_owned(),
                        counterparty: Some("Integration Test".to_owned()),
                        owner: None,
                        raw_input: None,
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                    },
                )?;
                Ok(p.id)
            })
            .unwrap()
    };

    // Confirm real Secret Service holds the key and unlocks DB on reopen.
    let fetched_key = provider
        .get_key()
        .unwrap()
        .expect("master key stored in Secret Service");
    assert_eq!(fetched_key.as_bytes().len(), 32);

    let reopened = StorageService::open_strict(path, arc_provider).unwrap();
    reopened
        .with_connection(|conn| {
            let p = repository::get_promise(conn, &created_id)?;
            assert_eq!(p.action_text, "Secret Service persisted promise");
            Ok(())
        })
        .unwrap();

    provider.delete_entry().unwrap();
    assert!(provider.get_key().unwrap().is_none());
}

#[test]
#[cfg(target_os = "windows")]
fn isolated_windows_credential_manager_roundtrip_does_not_touch_production_entry() {
    let unique_id = Uuid::now_v7().to_string();
    let provider = OsKeyringProvider::with_identity(
        "ai.projectora.oratray.test",
        format!("test-master-key-{unique_id}"),
    );
    let _cleanup = TestKeyringCleanup {
        provider: provider.clone(),
    };

    provider.delete_entry().unwrap();
    assert!(provider.get_key().unwrap().is_none());

    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let arc_provider: Arc<dyn KeyProvider> = Arc::new(provider.clone());

    let created_id = {
        let storage = StorageService::open_strict(path.clone(), arc_provider.clone())
            .expect("Windows Credential Manager roundtrip should initialize encrypted storage");
        storage
            .with_connection(|conn| {
                let p = repository::create_promise(
                    conn,
                    CreatePromiseInput {
                        action_text: "Windows Credential Manager persisted promise".to_owned(),
                        counterparty: Some("Aarav".to_owned()),
                        owner: None,
                        raw_input: None,
                        source_type: Some(SourceType::Manual),
                        source_ref: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                    },
                )?;
                Ok(p.id)
            })
            .unwrap()
    };

    let fetched = provider
        .get_key()
        .unwrap()
        .expect("32-byte master key should persist in Windows Credential Manager");
    assert_eq!(fetched.as_bytes().len(), 32);

    assert!(
        ora_tray_lib::platform::has_strict_user_only_dacl(&path)
            .expect("Windows NTFS DACL inspection should succeed"),
        "ora.db must carry a protected user-only DACL"
    );

    let reopened = StorageService::open_strict(path.clone(), arc_provider).unwrap();
    let pragmas = reopened.verify_security_pragmas().unwrap();
    assert_eq!(pragmas.journal_mode, "wal");
    assert!(pragmas.memory_security_enabled);
    assert_eq!(pragmas.temp_store, 2);

    reopened
        .with_connection(|conn| {
            let p = repository::get_promise(conn, &created_id)?;
            assert_eq!(
                p.action_text,
                "Windows Credential Manager persisted promise"
            );
            Ok(())
        })
        .unwrap();

    drop(reopened);
    provider.delete_entry().unwrap();
    assert!(provider.get_key().unwrap().is_none());
}

#[test]
fn real_plaintext_sqlite_database_is_rejected_and_preserved_byte_for_byte() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);

    // Create a genuine unencrypted SQLite database with a promises table.
    {
        let plain = Connection::open(&path).unwrap();
        plain
            .execute_batch(
                "CREATE TABLE promises (id TEXT PRIMARY KEY, action_text TEXT NOT NULL);
                 INSERT INTO promises (id, action_text) VALUES ('1', 'Unencrypted record');",
            )
            .unwrap();
    }
    let plain_snapshot = fs::read(&path).unwrap();
    assert!(plain_snapshot.starts_with(b"SQLite format 3\0"));

    let key = MasterKey::generate().unwrap();
    let provider = Arc::new(MemoryKeyProvider::with_key(key));
    let err = StorageService::open_strict(path.clone(), provider)
        .err()
        .expect("plaintext SQLite database must fail SQLCipher verification cleanly");
    assert!(matches!(err, StorageError::CorruptOrWrongKey(_)));
    assert_eq!(
        fs::read(&path).unwrap(),
        plain_snapshot,
        "plaintext database must not be modified or overwritten on rejection"
    );
}

#[test]
fn sqlcipher_memory_security_wal_and_sidecar_permissions_are_enforced() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());

    let storage = StorageService::open_strict(path.clone(), provider.clone()).unwrap();
    let pragmas = storage.verify_security_pragmas().unwrap();
    assert!(!pragmas.cipher_version.is_empty());
    assert!(pragmas.memory_security_enabled);
    assert_eq!(pragmas.temp_store, 2);
    assert_eq!(pragmas.journal_mode, "wal");

    storage
        .with_connection(|conn| {
            let _ = repository::create_promise(
                conn,
                CreatePromiseInput {
                    action_text: "Verify WAL and SHM protection".to_owned(),
                    counterparty: Some("Meera".to_owned()),
                    owner: None,
                    raw_input: None,
                    source_type: None,
                    source_ref: None,
                    due_at_ms: None,
                    due_timezone: None,
                    due_confidence: None,
                },
            )?;
            Ok(())
        })
        .unwrap();

    let wal_path = Path::new(&format!("{}-wal", path.display())).to_path_buf();
    let shm_path = Path::new(&format!("{}-shm", path.display())).to_path_buf();
    assert!(wal_path.exists());
    assert!(shm_path.exists());

    // Simulate permissive sidecar permissions / truncation and confirm subsequent query re-hardens.
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&wal_path, fs::Permissions::from_mode(0o644)).unwrap();
        fs::set_permissions(&shm_path, fs::Permissions::from_mode(0o644)).unwrap();
        storage
            .with_connection(|conn| {
                conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);")?;
                let _ = repository::list_promises(conn, ListPromisesQuery { status: None })?;
                Ok(())
            })
            .unwrap();

        assert_eq!(
            fs::metadata(dir.path()).unwrap().permissions().mode() & 0o777,
            0o700
        );
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
        if wal_path.exists() {
            assert_eq!(
                fs::metadata(&wal_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        if shm_path.exists() {
            assert_eq!(
                fs::metadata(&shm_path).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
    }

    #[cfg(target_os = "windows")]
    {
        assert!(ora_tray_lib::platform::has_strict_user_only_dacl(&path).unwrap());
        assert!(ora_tray_lib::platform::has_strict_user_only_dacl(&wal_path).unwrap());
        assert!(ora_tray_lib::platform::has_strict_user_only_dacl(&shm_path).unwrap());
    }

    // Reopen existing DB and verify memory security & WAL remain verified on reopen too.
    drop(storage);
    let reopened = StorageService::open_strict(path, provider).unwrap();
    let reopened_pragmas = reopened.verify_security_pragmas().unwrap();
    assert!(reopened_pragmas.memory_security_enabled);
    assert_eq!(reopened_pragmas.temp_store, 2);
    assert_eq!(reopened_pragmas.journal_mode, "wal");
}

#[test]
fn promise_state_invariants_and_confidence_rules_reject_invalid_mutations() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let storage = StorageService::open_strict(path, provider).unwrap();

    storage
        .with_connection(|conn| {
            // 1. Missing due date cannot carry non-'none' due confidence on create or update.
            let bad_create = repository::create_promise(
                conn,
                CreatePromiseInput {
                    action_text: "Undated cannot have exact confidence".to_owned(),
                    counterparty: None,
                    owner: None,
                    raw_input: None,
                    source_type: Some(SourceType::Manual),
                    source_ref: None,
                    due_at_ms: None,
                    due_timezone: None,
                    due_confidence: Some(DueConfidence::Exact),
                },
            );
            assert!(matches!(bad_create, Err(StorageError::InvalidInput(_))));

            // Unicode Indian name & Hinglish must succeed with canonical IANA timezone.
            let p_open = repository::create_promise(
                conn,
                CreatePromiseInput {
                    action_text: "Yash को quarterly notes भेजना है".to_owned(),
                    counterparty: Some("मीरा".to_owned()),
                    owner: None,
                    raw_input: None,
                    source_type: Some(SourceType::Manual),
                    source_ref: None,
                    due_at_ms: Some(1_850_000_000_000),
                    due_timezone: Some("asia/kolkata".to_owned()),
                    due_confidence: Some(DueConfidence::Inferred),
                },
            )?;
            assert_eq!(p_open.due_timezone, "Asia/Kolkata");

            let bad_update_conf = repository::update_promise(
                conn,
                UpdatePromiseInput {
                    id: p_open.id.clone(),
                    action_text: None,
                    counterparty: None,
                    owner: None,
                    due_at_ms: Some(None),
                    due_timezone: None,
                    due_confidence: Some(DueConfidence::Exact),
                    snoozed_until_ms: None,
                },
            );
            assert!(matches!(
                bad_update_conf,
                Err(StorageError::InvalidInput(_))
            ));

            // 2. Snoozing preserves Open status cleanly.
            let snoozed = repository::update_promise(
                conn,
                UpdatePromiseInput {
                    id: p_open.id.clone(),
                    action_text: None,
                    counterparty: None,
                    owner: None,
                    due_at_ms: None,
                    due_timezone: None,
                    due_confidence: None,
                    snoozed_until_ms: Some(Some(1_860_000_000_000)),
                },
            )?;
            assert_eq!(snoozed.status, PromiseStatus::Open);

            // 3. Complete promise -> becomes Done with completed_at_ms; forbidden further transitions fail.
            let done = repository::complete_promise(conn, &p_open.id)?;
            assert_eq!(done.status, PromiseStatus::Done);
            assert!(done.completed_at_ms.is_some());

            assert!(matches!(
                repository::complete_promise(conn, &p_open.id),
                Err(StorageError::InvalidStateTransition(_))
            ));
            assert!(matches!(
                repository::cancel_promise(conn, &p_open.id),
                Err(StorageError::InvalidStateTransition(_))
            ));
            assert!(matches!(
                repository::update_promise(
                    conn,
                    UpdatePromiseInput {
                        id: p_open.id.clone(),
                        action_text: Some("Mutate done".to_owned()),
                        counterparty: None,
                        owner: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                        snoozed_until_ms: None,
                    }
                ),
                Err(StorageError::InvalidStateTransition(_))
            ));

            // Verify completed_at_ms was preserved.
            let persisted_done = repository::get_promise(conn, &p_open.id)?;
            assert_eq!(persisted_done.completed_at_ms, done.completed_at_ms);

            // 4. Cancel promise -> becomes Cancelled without completed_at_ms; forbidden further transitions fail.
            let p_second = repository::create_promise(
                conn,
                CreatePromiseInput {
                    action_text: "Second open promise".to_owned(),
                    counterparty: None,
                    owner: None,
                    raw_input: None,
                    source_type: None,
                    source_ref: None,
                    due_at_ms: None,
                    due_timezone: None,
                    due_confidence: None,
                },
            )?;
            let cancelled = repository::cancel_promise(conn, &p_second.id)?;
            assert_eq!(cancelled.status, PromiseStatus::Cancelled);
            assert_eq!(cancelled.completed_at_ms, None);

            assert!(matches!(
                repository::complete_promise(conn, &p_second.id),
                Err(StorageError::InvalidStateTransition(_))
            ));
            assert!(matches!(
                repository::cancel_promise(conn, &p_second.id),
                Err(StorageError::InvalidStateTransition(_))
            ));
            assert!(matches!(
                repository::update_promise(
                    conn,
                    UpdatePromiseInput {
                        id: p_second.id.clone(),
                        action_text: Some("Mutate cancelled".to_owned()),
                        counterparty: None,
                        owner: None,
                        due_at_ms: None,
                        due_timezone: None,
                        due_confidence: None,
                        snoozed_until_ms: None,
                    }
                ),
                Err(StorageError::InvalidStateTransition(_))
            ));

            Ok(())
        })
        .unwrap();
}

#[test]
fn locked_vault_blocks_quick_capture_and_recovers_cleanly_after_retry_unlock() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());
    provider.set_locked(true);

    let service = PromiseService::with_provider(path.clone(), provider.clone());

    // 1. Vault unavailable at startup.
    let initial_status = service.initialize_blocking();
    assert!(!initial_status.ready);
    assert!(!initial_status.encrypted);
    assert!(!service.is_ready_cached());
    assert_eq!(
        initial_status.error_code.as_deref(),
        Some("keyring_unavailable")
    );
    assert!(
        !initial_status
            .error_message
            .as_deref()
            .unwrap_or("")
            .contains(&dir.path().display().to_string()),
        "frontend status must never expose full vault path"
    );

    // 2-3. Attempting Quick Capture while locked fails closed and writes NO database file.
    let save_err = tauri::async_runtime::block_on(service.create_promise(CreatePromiseInput {
        action_text: "Blocked capture while locked".to_owned(),
        counterparty: None,
        owner: None,
        raw_input: Some("Blocked capture while locked".to_owned()),
        source_type: Some(SourceType::QuickCapture),
        source_ref: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
    }))
    .unwrap_err();
    assert!(save_err.contains("locked"));
    assert!(
        !path.exists(),
        "no database file may be created during locked Quick Capture attempt"
    );

    // 4-6. Keyring becomes available -> Retry Unlock initializes encrypted DB & security pragmas.
    provider.set_locked(false);
    let recovered = tauri::async_runtime::block_on(service.retry_storage_unlock()).unwrap();
    assert!(recovered.ready);
    assert!(recovered.encrypted);
    assert!(service.is_ready_cached());
    assert_eq!(recovered.journal_mode.as_deref(), Some("wal"));

    let pragmas = tauri::async_runtime::block_on(service.verify_security_pragmas()).unwrap();
    assert!(pragmas.memory_security_enabled);
    assert_eq!(pragmas.temp_store, 2);

    // 7. Normal Quick Capture now persists cleanly inside encrypted storage.
    let created = tauri::async_runtime::block_on(service.create_promise(CreatePromiseInput {
        action_text: "Send notes to Yash by Friday 5pm".to_owned(),
        counterparty: None,
        owner: None,
        raw_input: Some("Send notes to Yash by Friday 5pm".to_owned()),
        source_type: Some(SourceType::QuickCapture),
        source_ref: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
    }))
    .unwrap();
    assert_eq!(created.source_type, SourceType::QuickCapture);

    let list = tauri::async_runtime::block_on(service.list_promises(ListPromisesQuery {
        status: Some(PromiseStatus::Open),
    }))
    .unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].id, created.id);
}

#[test]
fn concurrent_terminal_transitions_allow_only_single_winner() {
    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let service = PromiseService::with_provider(path, provider);
    assert!(service.initialize_blocking().ready);

    let created = tauri::async_runtime::block_on(service.create_promise(CreatePromiseInput {
        action_text: "Race complete vs cancel".to_owned(),
        counterparty: None,
        owner: None,
        raw_input: None,
        source_type: None,
        source_ref: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
    }))
    .unwrap();

    let svc1 = service.clone();
    let id1 = created.id.clone();
    let h1 = thread::spawn(move || tauri::async_runtime::block_on(svc1.complete_promise(id1)));

    let svc2 = service.clone();
    let id2 = created.id.clone();
    let h2 = thread::spawn(move || tauri::async_runtime::block_on(svc2.cancel_promise(id2)));

    let r1 = h1.join().unwrap();
    let r2 = h2.join().unwrap();

    // Exactly one terminal transition succeeds and the other is strictly rejected.
    assert_ne!(r1.is_ok(), r2.is_ok());

    let final_row = tauri::async_runtime::block_on(service.get_promise(created.id)).unwrap();
    if r1.is_ok() {
        assert_eq!(final_row.status, PromiseStatus::Done);
        assert!(final_row.completed_at_ms.is_some());
    } else {
        assert_eq!(final_row.status, PromiseStatus::Cancelled);
        assert_eq!(final_row.completed_at_ms, None);
    }
}

#[test]
fn promise_service_recovers_after_transient_keyring_backend_init_failure() {
    use ora_tray_lib::storage::key_provider::CredentialStoreBackend;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct FlakyBackend {
        unavailable: AtomicBool,
        core: Arc<keyring_core::CredentialStore>,
    }

    impl CredentialStoreBackend for FlakyBackend {
        fn backend_name(&self) -> &'static str {
            "FlakyTestKeyring"
        }

        fn create_store(&self) -> Result<Arc<keyring_core::CredentialStore>, keyring_core::Error> {
            if self.unavailable.load(Ordering::SeqCst) {
                return Err(keyring_core::Error::PlatformFailure(
                    "transient startup failure".into(),
                ));
            }
            Ok(Arc::clone(&self.core))
        }
    }

    let backend = Arc::new(FlakyBackend {
        unavailable: AtomicBool::new(true),
        core: keyring_core::mock::Store::new().unwrap(),
    });
    let provider = Arc::new(OsKeyringProvider::with_backend(
        "ai.projectora.oratray.test",
        format!("flaky-recovery-{}", Uuid::now_v7()),
        backend.clone(),
    ));

    let dir = TempDir::new().unwrap();
    let path = db_path(&dir);
    let service = PromiseService::with_provider(path.clone(), provider);

    // 1. Initial Secret Service outage fails closed cleanly.
    let initial = service.initialize_blocking();
    assert!(!initial.ready);
    assert_eq!(initial.error_code.as_deref(), Some("keyring_unavailable"));
    assert!(!path.exists());

    // 2. Service comes online -> Retry Unlock succeeds without restarting the app.
    backend.unavailable.store(false, Ordering::SeqCst);
    let retried = tauri::async_runtime::block_on(service.retry_storage_unlock()).unwrap();
    assert!(retried.ready);
    assert!(retried.encrypted);
    assert_eq!(retried.keyring_backend, "FlakyTestKeyring");
    assert!(path.exists());

    let saved = tauri::async_runtime::block_on(service.create_promise(CreatePromiseInput {
        action_text: "Persisted after D-Bus recovery".to_owned(),
        counterparty: None,
        owner: None,
        raw_input: None,
        source_type: None,
        source_ref: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
    }))
    .unwrap();
    assert_eq!(saved.action_text, "Persisted after D-Bus recovery");

    // 3. Date-only manual creation preserves explicit `due_has_time = false` semantics.
    let date_only = tauri::async_runtime::block_on(service.create_promise_with_due_flag(
        CreatePromiseInput {
            action_text: "Send tax summary to Priya".to_owned(),
            counterparty: Some("Priya".to_owned()),
            owner: None,
            raw_input: None,
            source_type: Some(SourceType::Manual),
            source_ref: None,
            due_at_ms: Some(1_800_000_000_000),
            due_timezone: Some("UTC".to_owned()),
            due_confidence: Some(DueConfidence::Inferred),
        },
        Some(false),
    ))
    .unwrap();
    assert_eq!(date_only.counterparty.as_deref(), Some("Priya"));
    assert_eq!(date_only.due_at_ms, Some(1_800_000_000_000));
    assert!(!date_only.due_has_time);
    assert_eq!(date_only.due_confidence, DueConfidence::Inferred);

    let timed = tauri::async_runtime::block_on(service.create_promise_with_due_flag(
        CreatePromiseInput {
            action_text: "Join release review".to_owned(),
            counterparty: Some("Yash".to_owned()),
            owner: None,
            raw_input: None,
            source_type: Some(SourceType::Manual),
            source_ref: None,
            due_at_ms: Some(1_800_003_600_000),
            due_timezone: Some("UTC".to_owned()),
            due_confidence: Some(DueConfidence::Exact),
        },
        Some(true),
    ))
    .unwrap();
    assert!(timed.due_has_time);
}
