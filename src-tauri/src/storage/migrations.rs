use std::collections::HashMap;

use rusqlite::{Connection, TransactionBehavior, params};

use crate::domain::now_unix_ms;

use super::error::StorageError;

#[derive(Debug, Clone, Copy)]
pub struct Migration {
    pub version: i64,
    pub name: &'static str,
    pub sql: &'static str,
}

pub const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        name: "initial_promises",
        sql: r#"
CREATE TABLE IF NOT EXISTS promises (
    id TEXT PRIMARY KEY NOT NULL,
    action_text TEXT NOT NULL CHECK (length(trim(action_text)) > 0),
    counterparty TEXT,
    owner TEXT NOT NULL DEFAULT 'me' CHECK (owner IN ('me', 'other', 'mutual')),
    raw_input TEXT NOT NULL CHECK (length(trim(raw_input)) > 0),
    source_type TEXT NOT NULL CHECK (source_type IN ('manual', 'quick_capture', 'whatsapp', 'email')),
    source_ref TEXT,
    due_at_ms INTEGER CHECK (due_at_ms IS NULL OR due_at_ms >= 0),
    due_timezone TEXT NOT NULL CHECK (length(trim(due_timezone)) > 0),
    due_confidence TEXT NOT NULL DEFAULT 'none' CHECK (due_confidence IN ('exact', 'inferred', 'ambiguous', 'none')),
    status TEXT NOT NULL DEFAULT 'open' CHECK (status IN ('open', 'done', 'cancelled')),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    completed_at_ms INTEGER,
    snoozed_until_ms INTEGER
) STRICT;

CREATE INDEX IF NOT EXISTS idx_promises_open_due_sort
ON promises (
    status,
    CASE WHEN due_at_ms IS NULL THEN 1 ELSE 0 END,
    due_at_ms ASC,
    created_at_ms DESC,
    id ASC
);

CREATE INDEX IF NOT EXISTS idx_promises_updated_at
ON promises (updated_at_ms DESC);

CREATE INDEX IF NOT EXISTS idx_promises_status_completed
ON promises (status, completed_at_ms DESC)
WHERE status != 'open';
"#,
    },
    Migration {
        version: 2,
        name: "import_tracking_and_due_time",
        sql: r#"
ALTER TABLE promises
ADD COLUMN due_has_time INTEGER NOT NULL DEFAULT 1 CHECK (due_has_time IN (0, 1));

ALTER TABLE promises
ADD COLUMN import_fingerprint TEXT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_promises_import_fingerprint
ON promises (import_fingerprint)
WHERE import_fingerprint IS NOT NULL;

CREATE TABLE IF NOT EXISTS import_batches (
    id TEXT PRIMARY KEY NOT NULL,
    source_type TEXT NOT NULL CHECK (source_type IN ('whatsapp', 'email')),
    source_name TEXT NOT NULL CHECK (length(trim(source_name)) > 0),
    source_hash TEXT NOT NULL CHECK (length(trim(source_hash)) > 0),
    total_messages INTEGER NOT NULL CHECK (total_messages >= 0),
    candidate_count INTEGER NOT NULL CHECK (candidate_count >= 0),
    accepted_count INTEGER NOT NULL DEFAULT 0 CHECK (accepted_count >= 0),
    rejected_count INTEGER NOT NULL DEFAULT 0 CHECK (rejected_count >= 0),
    imported_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS import_fingerprints (
    fingerprint TEXT PRIMARY KEY NOT NULL CHECK (length(trim(fingerprint)) > 0),
    batch_id TEXT NOT NULL REFERENCES import_batches(id) ON DELETE CASCADE,
    source_type TEXT NOT NULL CHECK (source_type IN ('whatsapp', 'email')),
    source_ref TEXT,
    decision TEXT NOT NULL CHECK (decision IN ('accepted', 'rejected')),
    promise_id TEXT REFERENCES promises(id) ON DELETE SET NULL,
    decided_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_import_fingerprints_batch
ON import_fingerprints (batch_id);
"#,
    },
    Migration {
        version: 3,
        name: "reminder_state_tracking",
        sql: r#"
CREATE TABLE IF NOT EXISTS promise_reminders (
    promise_id TEXT PRIMARY KEY NOT NULL REFERENCES promises(id) ON DELETE CASCADE,
    reminder_presented INTEGER NOT NULL DEFAULT 0 CHECK (reminder_presented IN (0, 1)),
    presented_due_ms INTEGER CHECK (presented_due_ms IS NULL OR presented_due_ms >= 0),
    last_notified_at_ms INTEGER CHECK (last_notified_at_ms IS NULL OR last_notified_at_ms >= 0),
    delivery_attempts INTEGER NOT NULL DEFAULT 0 CHECK (delivery_attempts >= 0),
    next_retry_at_ms INTEGER CHECK (next_retry_at_ms IS NULL OR next_retry_at_ms >= 0),
    last_delivery_error TEXT,
    active_delivery_token TEXT,
    os_notification_id TEXT,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS idx_promise_reminders_retry
ON promise_reminders (next_retry_at_ms)
WHERE next_retry_at_ms IS NOT NULL;
"#,
    },
    Migration {
        version: 4,
        name: "sync_and_conflict_tracking",
        sql: r#"
ALTER TABLE promises
ADD COLUMN sync_version TEXT NOT NULL DEFAULT '{}';

ALTER TABLE promises
ADD COLUMN last_origin_device_id TEXT;

ALTER TABLE promises
ADD COLUMN last_origin_seq INTEGER NOT NULL DEFAULT 0 CHECK (last_origin_seq >= 0);

CREATE TABLE IF NOT EXISTS sync_metadata (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    local_device_id TEXT NOT NULL CHECK (length(trim(local_device_id)) > 0),
    local_device_name TEXT NOT NULL CHECK (length(trim(local_device_name)) > 0),
    local_noise_pubkey BLOB NOT NULL,
    local_signing_pubkey BLOB NOT NULL,
    local_fingerprint TEXT NOT NULL CHECK (length(trim(local_fingerprint)) > 0),
    next_local_seq INTEGER NOT NULL DEFAULT 0 CHECK (next_local_seq >= 0),
    backfilled_v4 INTEGER NOT NULL DEFAULT 0 CHECK (backfilled_v4 IN (0, 1)),
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS sync_devices (
    device_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(device_id)) > 0),
    device_name TEXT NOT NULL CHECK (length(trim(device_name)) > 0),
    noise_pubkey BLOB NOT NULL,
    signing_pubkey BLOB NOT NULL,
    fingerprint TEXT NOT NULL CHECK (length(trim(fingerprint)) > 0),
    trust_state TEXT NOT NULL DEFAULT 'trusted' CHECK (trust_state IN ('trusted', 'revoked')),
    last_known_addrs_json TEXT NOT NULL DEFAULT '[]',
    paired_at_ms INTEGER NOT NULL,
    last_seen_at_ms INTEGER,
    last_sync_at_ms INTEGER,
    last_sync_status TEXT NOT NULL DEFAULT 'paired',
    last_sync_error TEXT,
    revoked_at_ms INTEGER
) STRICT;

CREATE TABLE IF NOT EXISTS sync_known_origins (
    device_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(device_id)) > 0),
    signing_pubkey BLOB NOT NULL,
    learned_from_device_id TEXT NOT NULL CHECK (length(trim(learned_from_device_id)) > 0),
    first_seen_at_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS sync_changes (
    seq_order INTEGER PRIMARY KEY AUTOINCREMENT,
    change_id TEXT UNIQUE NOT NULL CHECK (length(trim(change_id)) > 0),
    entity_id TEXT NOT NULL CHECK (length(trim(entity_id)) > 0),
    origin_device_id TEXT NOT NULL CHECK (length(trim(origin_device_id)) > 0),
    origin_seq INTEGER NOT NULL CHECK (origin_seq > 0),
    op_type TEXT NOT NULL CHECK (op_type IN ('upsert', 'tombstone')),
    version_vector_json TEXT NOT NULL,
    payload_json TEXT,
    origin_signing_pubkey BLOB NOT NULL,
    signature BLOB NOT NULL,
    created_at_ms INTEGER NOT NULL,
    received_from_device_id TEXT,
    UNIQUE (origin_device_id, origin_seq)
) STRICT;

CREATE INDEX IF NOT EXISTS idx_sync_changes_origin_seq
ON sync_changes (origin_device_id, origin_seq ASC);

CREATE INDEX IF NOT EXISTS idx_sync_changes_entity
ON sync_changes (entity_id, seq_order ASC);

CREATE TABLE IF NOT EXISTS sync_seen_changes (
    change_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(change_id)) > 0),
    origin_device_id TEXT NOT NULL CHECK (length(trim(origin_device_id)) > 0),
    origin_seq INTEGER NOT NULL CHECK (origin_seq > 0),
    seen_at_ms INTEGER NOT NULL,
    UNIQUE (origin_device_id, origin_seq)
) STRICT;

CREATE TABLE IF NOT EXISTS sync_peer_heads (
    peer_device_id TEXT NOT NULL REFERENCES sync_devices(device_id) ON DELETE CASCADE,
    origin_device_id TEXT NOT NULL CHECK (length(trim(origin_device_id)) > 0),
    acked_seq INTEGER NOT NULL CHECK (acked_seq >= 0),
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (peer_device_id, origin_device_id)
) STRICT;

CREATE TABLE IF NOT EXISTS sync_tombstones (
    entity_id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(entity_id)) > 0),
    sync_version TEXT NOT NULL,
    origin_device_id TEXT NOT NULL CHECK (length(trim(origin_device_id)) > 0),
    origin_seq INTEGER NOT NULL CHECK (origin_seq > 0),
    deleted_at_ms INTEGER NOT NULL,
    signature BLOB NOT NULL,
    retained_until_ms INTEGER NOT NULL
) STRICT;

CREATE TABLE IF NOT EXISTS sync_conflicts (
    id TEXT PRIMARY KEY NOT NULL CHECK (length(trim(id)) > 0),
    entity_id TEXT NOT NULL CHECK (length(trim(entity_id)) > 0),
    conflict_kind TEXT NOT NULL CHECK (conflict_kind IN ('update_vs_update', 'delete_vs_update', 'update_vs_delete')),
    local_version_json TEXT NOT NULL,
    remote_version_json TEXT NOT NULL,
    local_snapshot_json TEXT NOT NULL,
    remote_snapshot_json TEXT NOT NULL,
    local_origin_device_id TEXT NOT NULL,
    remote_origin_device_id TEXT NOT NULL,
    remote_change_id TEXT NOT NULL,
    local_updated_at_ms INTEGER NOT NULL,
    remote_updated_at_ms INTEGER NOT NULL,
    status TEXT NOT NULL DEFAULT 'unresolved' CHECK (status IN ('unresolved', 'resolved')),
    resolution_choice TEXT,
    resolved_at_ms INTEGER,
    resolved_change_id TEXT,
    created_at_ms INTEGER NOT NULL
) STRICT;

CREATE UNIQUE INDEX IF NOT EXISTS idx_sync_conflicts_active_entity
ON sync_conflicts (entity_id)
WHERE status = 'unresolved';

CREATE TABLE IF NOT EXISTS sync_used_nonces (
    nonce_b64 TEXT PRIMARY KEY NOT NULL CHECK (length(trim(nonce_b64)) > 0),
    expires_at_ms INTEGER NOT NULL,
    consumed_at_ms INTEGER NOT NULL
) STRICT;
"#,
    },
];

/// Applies all pending transactional schema migrations after the encrypted database has been unlocked.
pub fn apply_migrations(conn: &mut Connection) -> Result<usize, StorageError> {
    apply_migration_list(conn, MIGRATIONS)
}

/// Internal parameterized migration runner used in production and migration upgrade tests.
pub(crate) fn apply_migration_list(
    conn: &mut Connection,
    migrations: &[Migration],
) -> Result<usize, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    tx.execute_batch(
        r#"
        CREATE TABLE IF NOT EXISTS schema_migrations (
            version INTEGER PRIMARY KEY NOT NULL,
            name TEXT NOT NULL,
            applied_at_ms INTEGER NOT NULL
        ) STRICT;
        "#,
    )
    .map_err(|err| StorageError::MigrationFailed {
        version: 0,
        reason: err.to_string(),
    })?;

    let applied: HashMap<i64, String> = {
        let mut stmt = tx
            .prepare("SELECT version, name FROM schema_migrations ORDER BY version ASC")
            .map_err(|err| StorageError::MigrationFailed {
                version: 0,
                reason: err.to_string(),
            })?;

        let rows = stmt
            .query_map([], |row| {
                Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
            })
            .map_err(|err| StorageError::MigrationFailed {
                version: 0,
                reason: err.to_string(),
            })?;

        let mut map = HashMap::new();
        for row in rows {
            let (version, name) = row.map_err(|err| StorageError::MigrationFailed {
                version: 0,
                reason: err.to_string(),
            })?;
            map.insert(version, name);
        }
        map
    };

    let max_supported = migrations.iter().map(|m| m.version).max().unwrap_or(0);
    if let Some(&higher) = applied.keys().find(|&&v| v > max_supported) {
        return Err(StorageError::MigrationFailed {
            version: higher,
            reason: format!(
                "database schema version v{higher} is newer than supported version v{max_supported}"
            ),
        });
    }

    let mut applied_now = 0usize;
    for migration in migrations {
        if let Some(existing_name) = applied.get(&migration.version) {
            if existing_name != migration.name {
                return Err(StorageError::MigrationFailed {
                    version: migration.version,
                    reason: format!(
                        "migration name mismatch: expected '{}', found '{existing_name}'",
                        migration.name
                    ),
                });
            }
            continue;
        }

        tx.execute_batch(migration.sql)
            .map_err(|err| StorageError::MigrationFailed {
                version: migration.version,
                reason: err.to_string(),
            })?;

        tx.execute(
            "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
            params![migration.version, migration.name, now_unix_ms()],
        )
        .map_err(|err| StorageError::MigrationFailed {
            version: migration.version,
            reason: err.to_string(),
        })?;

        applied_now += 1;
    }

    tx.commit().map_err(|err| StorageError::MigrationFailed {
        version: max_supported,
        reason: err.to_string(),
    })?;

    Ok(applied_now)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::key_provider::MasterKey;

    #[test]
    fn incremental_migrations_preserve_data_and_reject_unknown_future_versions() {
        let mut conn = Connection::open_in_memory().expect("in-memory sqlite open");
        let key = MasterKey::generate().unwrap();
        let spec = key.to_sqlcipher_raw_key_spec();
        conn.key(None::<&str>, &*spec, false).unwrap();

        assert_eq!(
            apply_migration_list(&mut conn, &MIGRATIONS[..1]).unwrap(),
            1
        );
        assert_eq!(
            apply_migration_list(&mut conn, &MIGRATIONS[..1]).unwrap(),
            0
        );

        // Insert a v1 row before upgrading through v2 -> v3.
        conn.execute(
            "INSERT INTO promises (
                id, action_text, owner, raw_input, source_type, due_timezone,
                due_confidence, status, created_at_ms, updated_at_ms
            ) VALUES (?1, ?2, 'me', ?2, 'manual', 'UTC', 'none', 'open', 100, 100)",
            params!["01930000-0000-7000-8000-000000000001", "Verify v3 upgrade"],
        )
        .unwrap();

        assert_eq!(
            apply_migration_list(&mut conn, &MIGRATIONS[..3]).unwrap(),
            2
        );
        assert_eq!(
            apply_migration_list(&mut conn, &MIGRATIONS[..3]).unwrap(),
            0
        );

        // Insert a v3 reminder row alongside the promise before upgrading to v4.
        conn.execute(
            "INSERT INTO promise_reminders (
                promise_id, reminder_presented, delivery_attempts, updated_at_ms
            ) VALUES (?1, 1, 1, 200)",
            params!["01930000-0000-7000-8000-000000000001"],
        )
        .unwrap();

        assert_eq!(apply_migration_list(&mut conn, MIGRATIONS).unwrap(), 1);
        assert_eq!(apply_migration_list(&mut conn, MIGRATIONS).unwrap(), 0);

        let (preserved_action, due_has_time, sync_version): (String, i64, String) = conn
            .query_row(
                "SELECT action_text, due_has_time, sync_version FROM promises WHERE id = '01930000-0000-7000-8000-000000000001'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .unwrap();
        assert_eq!(preserved_action, "Verify v3 upgrade");
        assert_eq!(due_has_time, 1);
        assert_eq!(sync_version, "{}");

        let reminder_presented: i64 = conn
            .query_row(
                "SELECT reminder_presented FROM promise_reminders WHERE promise_id = '01930000-0000-7000-8000-000000000001'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(reminder_presented, 1);

        let v5_list = [
            MIGRATIONS[0],
            MIGRATIONS[1],
            MIGRATIONS[2],
            MIGRATIONS[3],
            Migration {
                version: 5,
                name: "add_notes_col",
                sql: "ALTER TABLE promises ADD COLUMN note TEXT;",
            },
        ];
        assert_eq!(apply_migration_list(&mut conn, &v5_list).unwrap(), 1);

        // Downgrading code against a DB already at v5 must fail closed rather than ignore v5.
        let err = apply_migration_list(&mut conn, MIGRATIONS).unwrap_err();
        assert!(matches!(
            err,
            StorageError::MigrationFailed { version: 5, .. }
        ));
    }
}
