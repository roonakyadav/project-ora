use std::collections::{BTreeMap, HashMap};

use rusqlite::{Connection, OptionalExtension, Row, Transaction, TransactionBehavior, params};
use uuid::Uuid;

use crate::domain::sync::{
    CausalOrdering, ConflictResolutionChoice, ConflictSnapshot, PromiseSyncPayload,
    ResolveConflictRequest, SignedSyncChange, SyncConflictKind, SyncConflictRecord, SyncDeviceInfo,
    SyncOpType, SyncTrustState, VersionVector, default_local_device_name, normalize_device_name,
    parse_uuid_canonical, sanitize_sync_source_ref,
};
use crate::domain::{DueConfidence, Promise, PromiseStatus, now_unix_ms};
use crate::sync::crypto::{LocalSyncIdentity, constant_time_eq_bytes, verify_signed_change};

use super::error::StorageError;
use super::key_provider::{DeviceIdentitySecret, IdentityKeyProvider};
use super::repository::{PROMISE_COLUMNS, map_promise_row};

pub const TOMBSTONE_RETENTION_MS: i64 = 30 * 24 * 60 * 60 * 1_000;
pub const MAX_SYNC_BATCH_CHANGES: usize = 32;
pub const MAX_SYNC_BATCH_BYTES: usize = 44_000;

pub type LocalIdentityPublicInfo = (String, String, [u8; 32], [u8; 32], String);
type ExistingSyncMetaRow = (String, String, Vec<u8>, Vec<u8>, i64);
type StoredIdentityPubRow = (String, String, Vec<u8>, Vec<u8>, String);

#[derive(Debug, Clone, Default)]
pub struct AppliedBatchReport {
    pub applied_count: usize,
    pub duplicate_count: usize,
    pub stale_count: usize,
    pub conflicts_detected: usize,
    pub promises_changed: bool,
    pub acked_heads: BTreeMap<String, u64>,
}

/// Initializes or verifies the device's persistent CSPRNG sync identity against `sync_metadata`
/// fail-closed, and backfills any pre-v4 promises with signed causal origin records.
pub fn initialize_or_verify_sync_identity(
    conn: &mut Connection,
    identity_provider: &dyn IdentityKeyProvider,
    preferred_device_name: Option<&str>,
) -> Result<LocalSyncIdentity, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let existing_meta: Option<ExistingSyncMetaRow> = tx
        .query_row(
            "SELECT local_device_id, local_device_name, local_noise_pubkey, local_signing_pubkey, backfilled_v4
             FROM sync_metadata WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    let identity = match existing_meta {
        Some((stored_id, stored_name, stored_noise, stored_signing, _)) => {
            let secret = identity_provider.get_identity()?.ok_or_else(|| {
                StorageError::SyncIdentityUnavailable("missing_device_identity_key".to_owned())
            })?;
            let derived = LocalSyncIdentity::from_secret(&secret, &stored_name)?;
            if derived.device_id != stored_id
                || !constant_time_eq_bytes(&derived.noise_public_key, &stored_noise)
                || !constant_time_eq_bytes(&derived.signing_public_key, &stored_signing)
            {
                return Err(StorageError::SyncIdentityUnavailable(
                    "identity_key_mismatch".to_owned(),
                ));
            }
            derived
        }
        None => {
            let secret = match identity_provider.get_identity()? {
                Some(existing_secret) => existing_secret,
                None => {
                    let generated = DeviceIdentitySecret::generate()?;
                    identity_provider.set_identity(&generated)?;
                    generated
                }
            };
            let device_name = preferred_device_name
                .and_then(|n| normalize_device_name(n).ok())
                .unwrap_or_else(default_local_device_name);
            let identity = LocalSyncIdentity::from_secret(&secret, device_name)?;
            let now = now_unix_ms();
            tx.execute(
                "INSERT INTO sync_metadata (
                    id, local_device_id, local_device_name, local_noise_pubkey, local_signing_pubkey,
                    local_fingerprint, next_local_seq, backfilled_v4, created_at_ms, updated_at_ms
                 ) VALUES (1, ?1, ?2, ?3, ?4, ?5, 0, 0, ?6, ?6)",
                params![
                    &identity.device_id,
                    &identity.device_name,
                    identity.noise_public_key.as_slice(),
                    identity.signing_public_key.as_slice(),
                    &identity.fingerprint,
                    now,
                ],
            )?;
            identity
        }
    };

    backfill_pre_v4_promises_in_tx(&tx, &identity)?;
    tx.commit()?;
    Ok(identity)
}

fn backfill_pre_v4_promises_in_tx(
    tx: &Transaction<'_>,
    identity: &LocalSyncIdentity,
) -> Result<(), StorageError> {
    let backfilled: i64 = tx.query_row(
        "SELECT backfilled_v4 FROM sync_metadata WHERE id = 1",
        [],
        |r| r.get(0),
    )?;
    if backfilled != 0 {
        return Ok(());
    }

    let select_sql = format!(
        "SELECT {PROMISE_COLUMNS} FROM promises WHERE sync_version = '{{}}' OR trim(sync_version) = '' ORDER BY created_at_ms ASC, id ASC"
    );
    let legacy_promises = {
        let mut stmt = tx.prepare(&select_sql)?;
        let rows = stmt.query_map([], map_promise_row)?;
        let mut list = Vec::new();
        for row in rows {
            list.push(row?);
        }
        list
    };

    for promise in legacy_promises {
        let _ = record_local_promise_change_in_tx(tx, &promise, Some(identity))?;
    }

    tx.execute(
        "UPDATE sync_metadata SET backfilled_v4 = 1, updated_at_ms = ?1 WHERE id = 1",
        params![now_unix_ms()],
    )?;
    Ok(())
}

/// Checks whether sync metadata exists; if sync is initialized, requires matching unlocked signer.
fn require_sync_actor_if_enabled<'a>(
    tx: &Transaction<'_>,
    sync_actor: Option<&'a LocalSyncIdentity>,
) -> Result<Option<(&'a LocalSyncIdentity, u64)>, StorageError> {
    let meta: Option<(String, i64)> = tx
        .query_row(
            "SELECT local_device_id, next_local_seq FROM sync_metadata WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;

    let Some((stored_id, next_seq_i64)) = meta else {
        return Ok(None);
    };
    let actor = sync_actor.ok_or_else(|| {
        StorageError::SyncIdentityUnavailable("sync_signer_not_unlocked".to_owned())
    })?;
    if actor.device_id != stored_id {
        return Err(StorageError::SyncIdentityUnavailable(
            "sync_signer_device_id_mismatch".to_owned(),
        ));
    }
    let next_seq = u64::try_from(next_seq_i64).unwrap_or(0);
    Ok(Some((actor, next_seq)))
}

/// Records an `Upsert` change inside the active promise creation/update transaction.
pub fn record_local_promise_change_in_tx(
    tx: &Transaction<'_>,
    promise: &Promise,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Option<String>, StorageError> {
    let Some((actor, prev_seq)) = require_sync_actor_if_enabled(tx, sync_actor)? else {
        return Ok(None);
    };

    let existing_vv_raw: Option<String> = tx
        .query_row(
            "SELECT sync_version FROM promises WHERE id = ?1",
            params![&promise.id],
            |r| r.get(0),
        )
        .optional()?;

    let mut vv = match existing_vv_raw.as_deref() {
        Some(raw) => VersionVector::parse_json(raw).map_err(StorageError::InvalidInput)?,
        None => VersionVector::new(),
    };

    let seq = prev_seq
        .checked_add(1)
        .ok_or_else(|| StorageError::InvalidInput("local sequence overflow".to_owned()))?;
    vv.advance_to(&actor.device_id, seq)
        .map_err(StorageError::InvalidInput)?;

    let change_id = Uuid::now_v7().hyphenated().to_string();
    let mut payload = PromiseSyncPayload::from_promise(promise);
    payload
        .normalize_and_validate()
        .map_err(StorageError::InvalidInput)?;

    let now = now_unix_ms();
    let signed = actor.sign_sync_change(
        &change_id,
        &promise.id,
        seq,
        SyncOpType::Upsert,
        &vv,
        Some(&payload),
        now,
    )?;

    persist_signed_change_in_tx(tx, &signed, None, now)?;

    let vv_json = vv.to_canonical_json();
    let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE promises SET sync_version = ?2, last_origin_device_id = ?3, last_origin_seq = ?4 WHERE id = ?1",
        params![&promise.id, &vv_json, &actor.device_id, seq_i64],
    )?;
    tx.execute(
        "UPDATE sync_metadata SET next_local_seq = ?1, updated_at_ms = ?2 WHERE id = 1",
        params![seq_i64, now],
    )?;
    // If deleting/mutating an entity via normal path while an obsolete tombstone remained, clear tombstone.
    tx.execute(
        "DELETE FROM sync_tombstones WHERE entity_id = ?1",
        params![&promise.id],
    )?;

    Ok(Some(change_id))
}

/// Records a logical tombstone inside the active promise deletion transaction.
pub fn record_local_tombstone_in_tx(
    tx: &Transaction<'_>,
    entity_id: &str,
    existing_vv: &VersionVector,
    deleted_at_ms: i64,
    sync_actor: Option<&LocalSyncIdentity>,
) -> Result<Option<String>, StorageError> {
    let Some((actor, prev_seq)) = require_sync_actor_if_enabled(tx, sync_actor)? else {
        return Ok(None);
    };

    let mut vv = existing_vv.clone();
    let seq = prev_seq
        .checked_add(1)
        .ok_or_else(|| StorageError::InvalidInput("local sequence overflow".to_owned()))?;
    vv.advance_to(&actor.device_id, seq)
        .map_err(StorageError::InvalidInput)?;

    let change_id = Uuid::now_v7().hyphenated().to_string();
    let signed = actor.sign_sync_change(
        &change_id,
        entity_id,
        seq,
        SyncOpType::Tombstone,
        &vv,
        None,
        deleted_at_ms,
    )?;

    persist_signed_change_in_tx(tx, &signed, None, deleted_at_ms)?;

    let vv_json = vv.to_canonical_json();
    let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
    let retained_until = deleted_at_ms.saturating_add(TOMBSTONE_RETENTION_MS);

    tx.execute(
        "INSERT INTO sync_tombstones (
            entity_id, sync_version, origin_device_id, origin_seq, deleted_at_ms, signature, retained_until_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(entity_id) DO UPDATE SET
            sync_version = excluded.sync_version,
            origin_device_id = excluded.origin_device_id,
            origin_seq = excluded.origin_seq,
            deleted_at_ms = excluded.deleted_at_ms,
            signature = excluded.signature,
            retained_until_ms = excluded.retained_until_ms",
        params![
            entity_id,
            &vv_json,
            &actor.device_id,
            seq_i64,
            deleted_at_ms,
            &signed.signature,
            retained_until,
        ],
    )?;

    tx.execute(
        "UPDATE sync_metadata SET next_local_seq = ?1, updated_at_ms = ?2 WHERE id = 1",
        params![seq_i64, deleted_at_ms],
    )?;

    Ok(Some(change_id))
}

fn persist_signed_change_in_tx(
    tx: &Transaction<'_>,
    change: &SignedSyncChange,
    received_from_peer_id: Option<&str>,
    seen_at_ms: i64,
) -> Result<(), StorageError> {
    let vv_json = change.version_vector.to_canonical_json();
    let payload_json = change
        .payload
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| StorageError::InvalidInput(format!("serialize sync payload: {e}")))?;
    let origin_seq_i64 = i64::try_from(change.origin_seq)
        .map_err(|_| StorageError::InvalidInput("origin_seq overflow".to_owned()))?;

    tx.execute(
        "INSERT OR IGNORE INTO sync_changes (
            change_id, entity_id, origin_device_id, origin_seq, op_type,
            version_vector_json, payload_json, origin_signing_pubkey, signature,
            created_at_ms, received_from_device_id
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            &change.change_id,
            &change.entity_id,
            &change.origin_device_id,
            origin_seq_i64,
            change.op_type.as_str(),
            &vv_json,
            &payload_json,
            &change.origin_signing_pubkey,
            &change.signature,
            change.created_at_ms,
            received_from_peer_id,
        ],
    )?;

    tx.execute(
        "INSERT OR IGNORE INTO sync_seen_changes (change_id, origin_device_id, origin_seq, seen_at_ms)
         VALUES (?1, ?2, ?3, ?4)",
        params![
            &change.change_id,
            &change.origin_device_id,
            origin_seq_i64,
            seen_at_ms,
        ],
    )?;

    Ok(())
}

pub fn load_local_identity_public_info(
    conn: &Connection,
) -> Result<Option<LocalIdentityPublicInfo>, StorageError> {
    let row: Option<StoredIdentityPubRow> = conn
        .query_row(
            "SELECT local_device_id, local_device_name, local_noise_pubkey, local_signing_pubkey, local_fingerprint
             FROM sync_metadata WHERE id = 1",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
        )
        .optional()?;

    let Some((id, name, noise_vec, sig_vec, fp)) = row else {
        return Ok(None);
    };
    if noise_vec.len() != 32 || sig_vec.len() != 32 {
        return Err(StorageError::InvalidKeyMaterial(
            "invalid_stored_public_key_len".to_owned(),
        ));
    }
    let mut noise = [0u8; 32];
    let mut sig = [0u8; 32];
    noise.copy_from_slice(&noise_vec);
    sig.copy_from_slice(&sig_vec);
    Ok(Some((id, name, noise, sig, fp)))
}

pub fn rename_local_device(conn: &mut Connection, new_name: &str) -> Result<String, StorageError> {
    let clean = normalize_device_name(new_name).map_err(StorageError::InvalidInput)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let affected = tx.execute(
        "UPDATE sync_metadata SET local_device_name = ?1, updated_at_ms = ?2 WHERE id = 1",
        params![&clean, now_unix_ms()],
    )?;
    if affected == 0 {
        return Err(StorageError::SyncIdentityUnavailable(
            "sync_identity_not_initialized".to_owned(),
        ));
    }
    tx.commit()?;
    Ok(clean)
}

#[derive(Debug, Clone)]
pub struct TrustedPeerRecord {
    pub info: SyncDeviceInfo,
    pub noise_pubkey: [u8; 32],
    pub signing_pubkey: [u8; 32],
}

fn map_peer_record(row: &Row<'_>) -> rusqlite::Result<TrustedPeerRecord> {
    let trust_raw: String = row.get(5)?;
    let addrs_json: String = row.get(6)?;
    let noise_vec: Vec<u8> = row.get(2)?;
    let signing_vec: Vec<u8> = row.get(3)?;
    let trust_state = SyncTrustState::parse(&trust_raw).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            5,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(std::io::ErrorKind::InvalidData, e)),
        )
    })?;
    let last_known_addrs: Vec<String> = serde_json::from_str(&addrs_json).unwrap_or_default();

    let mut noise_pubkey = [0u8; 32];
    let mut signing_pubkey = [0u8; 32];
    if noise_vec.len() != 32 || signing_vec.len() != 32 {
        return Err(rusqlite::Error::FromSqlConversionFailure(
            2,
            rusqlite::types::Type::Blob,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "peer pubkey length must be 32",
            )),
        ));
    }
    noise_pubkey.copy_from_slice(&noise_vec);
    signing_pubkey.copy_from_slice(&signing_vec);

    Ok(TrustedPeerRecord {
        info: SyncDeviceInfo {
            device_id: row.get(0)?,
            device_name: row.get(1)?,
            fingerprint: row.get(4)?,
            trust_state,
            last_known_addrs,
            paired_at_ms: row.get(7)?,
            last_seen_at_ms: row.get(8)?,
            last_sync_at_ms: row.get(9)?,
            last_sync_status: row.get(10)?,
            last_sync_error: row.get(11)?,
            revoked_at_ms: row.get(12)?,
            is_discovered_on_lan: false,
        },
        noise_pubkey,
        signing_pubkey,
    })
}

const SYNC_DEVICE_COLS: &str = "\
    device_id, device_name, noise_pubkey, signing_pubkey, fingerprint, trust_state, \
    last_known_addrs_json, paired_at_ms, last_seen_at_ms, last_sync_at_ms, \
    last_sync_status, last_sync_error, revoked_at_ms";

pub fn list_sync_devices(conn: &Connection) -> Result<Vec<TrustedPeerRecord>, StorageError> {
    let sql = format!(
        "SELECT {SYNC_DEVICE_COLS} FROM sync_devices ORDER BY trust_state ASC, paired_at_ms DESC"
    );
    let mut stmt = conn.prepare(&sql)?;
    let rows = stmt.query_map([], map_peer_record)?;
    let mut list = Vec::new();
    for r in rows {
        list.push(r?);
    }
    Ok(list)
}

pub fn get_sync_device(
    conn: &Connection,
    device_id: &str,
) -> Result<Option<TrustedPeerRecord>, StorageError> {
    let canonical =
        parse_uuid_canonical(device_id, "device_id").map_err(StorageError::InvalidInput)?;
    let sql = format!("SELECT {SYNC_DEVICE_COLS} FROM sync_devices WHERE device_id = ?1");
    let rec = conn
        .query_row(&sql, params![canonical], map_peer_record)
        .optional()?;
    Ok(rec)
}

/// Persists a verified mutually-approved peer into `sync_devices`, refusing silent pubkey changes
/// for an already-known `device_id`.
#[allow(clippy::too_many_arguments)]
pub fn save_paired_device(
    conn: &mut Connection,
    local_device_id: &str,
    peer_device_id: &str,
    peer_device_name: &str,
    noise_pubkey: &[u8; 32],
    signing_pubkey: &[u8; 32],
    fingerprint: &str,
    endpoints: &[String],
) -> Result<SyncDeviceInfo, StorageError> {
    let canonical_peer = parse_uuid_canonical(peer_device_id, "peer device_id")
        .map_err(StorageError::InvalidInput)?;
    if canonical_peer == local_device_id {
        return Err(StorageError::InvalidInput(
            "cannot pair a device with itself".to_owned(),
        ));
    }
    let clean_name = normalize_device_name(peer_device_name).map_err(StorageError::InvalidInput)?;
    let addrs_json = serde_json::to_string(endpoints)
        .map_err(|e| StorageError::InvalidInput(format!("endpoints serialization error: {e}")))?;
    let now = now_unix_ms();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let existing: Option<(Vec<u8>, Vec<u8>, String)> = tx
        .query_row(
            "SELECT noise_pubkey, signing_pubkey, trust_state FROM sync_devices WHERE device_id = ?1",
            params![&canonical_peer],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    if let Some((old_noise, old_signing, trust_state)) = existing {
        if trust_state == "revoked" {
            return Err(StorageError::InvalidInput(
                "device was revoked; unrevoke or use a fresh identity before re-pairing".to_owned(),
            ));
        }
        if !constant_time_eq_bytes(&old_noise, noise_pubkey)
            || !constant_time_eq_bytes(&old_signing, signing_pubkey)
        {
            return Err(StorageError::InvalidInput(
                "refusing silent public key swap for existing paired device_id".to_owned(),
            ));
        }
        tx.execute(
            "UPDATE sync_devices
             SET device_name = ?2, last_known_addrs_json = ?3, last_seen_at_ms = ?4, last_sync_status = 'paired', last_sync_error = NULL
             WHERE device_id = ?1",
            params![&canonical_peer, &clean_name, &addrs_json, now],
        )?;
    } else {
        tx.execute(
            "INSERT INTO sync_devices (
                device_id, device_name, noise_pubkey, signing_pubkey, fingerprint, trust_state,
                last_known_addrs_json, paired_at_ms, last_seen_at_ms, last_sync_status
             ) VALUES (?1, ?2, ?3, ?4, ?5, 'trusted', ?6, ?7, ?7, 'paired')",
            params![
                &canonical_peer,
                &clean_name,
                noise_pubkey.as_slice(),
                signing_pubkey.as_slice(),
                fingerprint,
                &addrs_json,
                now,
            ],
        )?;
    }

    let select_sql = format!("SELECT {SYNC_DEVICE_COLS} FROM sync_devices WHERE device_id = ?1");
    let updated = tx.query_row(&select_sql, params![&canonical_peer], map_peer_record)?;
    tx.commit()?;
    Ok(updated.info)
}

pub fn rename_paired_device(
    conn: &mut Connection,
    device_id: &str,
    new_name: &str,
) -> Result<SyncDeviceInfo, StorageError> {
    let canonical =
        parse_uuid_canonical(device_id, "device_id").map_err(StorageError::InvalidInput)?;
    let clean = normalize_device_name(new_name).map_err(StorageError::InvalidInput)?;
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let affected = tx.execute(
        "UPDATE sync_devices SET device_name = ?2 WHERE device_id = ?1",
        params![&canonical, &clean],
    )?;
    if affected == 0 {
        return Err(StorageError::NotFound(canonical));
    }
    let select_sql = format!("SELECT {SYNC_DEVICE_COLS} FROM sync_devices WHERE device_id = ?1");
    let rec = tx.query_row(&select_sql, params![&canonical], map_peer_record)?;
    tx.commit()?;
    Ok(rec.info)
}

pub fn revoke_paired_device(
    conn: &mut Connection,
    device_id: &str,
) -> Result<SyncDeviceInfo, StorageError> {
    let canonical =
        parse_uuid_canonical(device_id, "device_id").map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let affected = tx.execute(
        "UPDATE sync_devices
         SET trust_state = 'revoked', revoked_at_ms = COALESCE(revoked_at_ms, ?2), last_sync_status = 'revoked'
         WHERE device_id = ?1",
        params![&canonical, now],
    )?;
    if affected == 0 {
        return Err(StorageError::NotFound(canonical));
    }
    let select_sql = format!("SELECT {SYNC_DEVICE_COLS} FROM sync_devices WHERE device_id = ?1");
    let rec = tx.query_row(&select_sql, params![&canonical], map_peer_record)?;
    tx.commit()?;
    Ok(rec.info)
}

pub fn update_peer_sync_telemetry(
    conn: &mut Connection,
    device_id: &str,
    addrs: Option<&[String]>,
    seen: bool,
    synced: bool,
    status_label: &str,
    error_message: Option<&str>,
) -> Result<(), StorageError> {
    let canonical =
        parse_uuid_canonical(device_id, "device_id").map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    if let Some(endpoints) = addrs {
        let json = serde_json::to_string(endpoints).map_err(|e| {
            StorageError::InvalidInput(format!("endpoints serialization error: {e}"))
        })?;
        tx.execute(
            "UPDATE sync_devices SET last_known_addrs_json = ?2 WHERE device_id = ?1",
            params![&canonical, json],
        )?;
    }
    tx.execute(
        "UPDATE sync_devices
         SET last_seen_at_ms = CASE WHEN ?2 = 1 THEN ?3 ELSE last_seen_at_ms END,
             last_sync_at_ms = CASE WHEN ?4 = 1 THEN ?3 ELSE last_sync_at_ms END,
             last_sync_status = ?5,
             last_sync_error = ?6
         WHERE device_id = ?1",
        params![
            &canonical,
            i64::from(seen),
            now,
            i64::from(synced),
            status_label,
            error_message,
        ],
    )?;
    tx.commit()?;
    Ok(())
}

/// Tracks consumed one-time pairing nonces atomically across restarts to defeat replays.
pub fn consume_pairing_nonce(
    conn: &mut Connection,
    nonce_b64: &str,
    expires_at_ms: i64,
    now_ms: i64,
) -> Result<(), StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute(
        "DELETE FROM sync_used_nonces WHERE expires_at_ms < ?1",
        params![now_ms],
    )?;
    let affected = tx.execute(
        "INSERT OR IGNORE INTO sync_used_nonces (nonce_b64, expires_at_ms, consumed_at_ms)
         VALUES (?1, ?2, ?3)",
        params![nonce_b64, expires_at_ms, now_ms],
    )?;
    if affected == 0 {
        return Err(StorageError::InvalidInput(
            "pairing invitation nonce was already used".to_owned(),
        ));
    }
    tx.commit()?;
    Ok(())
}

pub fn is_pairing_nonce_used(conn: &Connection, nonce_b64: &str) -> Result<bool, StorageError> {
    let found: Option<i64> = conn
        .query_row(
            "SELECT 1 FROM sync_used_nonces WHERE nonce_b64 = ?1 LIMIT 1",
            params![nonce_b64],
            |r| r.get(0),
        )
        .optional()?;
    Ok(found.is_some())
}

/// Computes local contiguous max sequence received per origin (`origin_device_id -> max_seq`).
pub fn get_local_have_heads(conn: &Connection) -> Result<BTreeMap<String, u64>, StorageError> {
    let mut stmt = conn.prepare(
        "SELECT origin_device_id, MAX(origin_seq) FROM sync_seen_changes GROUP BY origin_device_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut map = BTreeMap::new();
    for r in rows {
        let (dev, seq_i64) = r?;
        if let Ok(seq) = u64::try_from(seq_i64) {
            map.insert(dev, seq);
        }
    }
    Ok(map)
}

/// Selects bounded signed changes missing from `peer_have_heads` in causal local arrival order (`seq_order ASC`).
pub fn list_unsynced_changes_for_peer(
    conn: &Connection,
    peer_have_heads: &BTreeMap<String, u64>,
    max_changes: usize,
    max_bytes: usize,
) -> Result<(Vec<SignedSyncChange>, bool), StorageError> {
    let mut stmt = conn.prepare(
        "SELECT change_id, entity_id, origin_device_id, origin_seq, op_type,
                version_vector_json, payload_json, origin_signing_pubkey, signature, created_at_ms
         FROM sync_changes
         ORDER BY seq_order ASC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, i64>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, Option<String>>(6)?,
            r.get::<_, Vec<u8>>(7)?,
            r.get::<_, Vec<u8>>(8)?,
            r.get::<_, i64>(9)?,
        ))
    })?;

    let mut batch = Vec::new();
    let mut approx_bytes = 0usize;
    let mut has_more = false;

    for row in rows {
        let (
            change_id,
            entity_id,
            origin_device_id,
            origin_seq_i64,
            op_type_raw,
            vv_json,
            payload_json,
            origin_signing_pubkey,
            signature,
            created_at_ms,
        ) = row?;

        let origin_seq = u64::try_from(origin_seq_i64).unwrap_or(0);
        let peer_seq = peer_have_heads.get(&origin_device_id).copied().unwrap_or(0);
        if origin_seq <= peer_seq {
            continue;
        }

        let op_type = SyncOpType::parse(&op_type_raw).map_err(StorageError::InvalidInput)?;
        let version_vector =
            VersionVector::parse_json(&vv_json).map_err(StorageError::InvalidInput)?;
        let payload: Option<PromiseSyncPayload> = payload_json
            .as_deref()
            .map(serde_json::from_str)
            .transpose()
            .map_err(|e| StorageError::InvalidInput(format!("corrupt cached sync payload: {e}")))?;

        let item = SignedSyncChange {
            change_id,
            entity_id,
            origin_device_id,
            origin_seq,
            op_type,
            version_vector,
            payload,
            created_at_ms,
            origin_signing_pubkey,
            signature,
        };
        let encoded_len = serde_json::to_vec(&item).map(|v| v.len()).unwrap_or(2048);

        if !batch.is_empty()
            && (batch.len() >= max_changes || approx_bytes + encoded_len > max_bytes)
        {
            has_more = true;
            break;
        }

        approx_bytes += encoded_len;
        batch.push(item);
    }

    Ok((batch, has_more))
}

pub fn record_peer_acked_heads(
    conn: &mut Connection,
    peer_device_id: &str,
    acked_heads: &BTreeMap<String, u64>,
) -> Result<(), StorageError> {
    let canonical_peer = parse_uuid_canonical(peer_device_id, "peer_device_id")
        .map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    for (origin, &seq) in acked_heads {
        if seq == 0 {
            continue;
        }
        let Ok(canonical_origin) = parse_uuid_canonical(origin, "origin_device_id") else {
            continue;
        };
        let seq_i64 = i64::try_from(seq).unwrap_or(i64::MAX);
        tx.execute(
            "INSERT INTO sync_peer_heads (peer_device_id, origin_device_id, acked_seq, updated_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(peer_device_id, origin_device_id) DO UPDATE SET
                acked_seq = MAX(sync_peer_heads.acked_seq, excluded.acked_seq),
                updated_at_ms = excluded.updated_at_ms",
            params![&canonical_peer, &canonical_origin, seq_i64, now],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Applies an authenticated remote batch atomically in a single immediate SQLite transaction.
/// Verifies every origin Ed25519 signature, rejects revoked/mismatched origins, deduplicates IDs,
/// detects causal ordering vs conflicts, and preserves local snooze/reminder semantics.
pub fn apply_incoming_sync_batch(
    conn: &mut Connection,
    local_identity: &LocalSyncIdentity,
    from_peer_id: &str,
    changes: &[SignedSyncChange],
) -> Result<AppliedBatchReport, StorageError> {
    if changes.len() > MAX_SYNC_BATCH_CHANGES {
        return Err(StorageError::InvalidInput(
            "incoming sync batch exceeds maximum change count".to_owned(),
        ));
    }

    let canonical_from =
        parse_uuid_canonical(from_peer_id, "from_peer_id").map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;

    let peer_trust: Option<String> = tx
        .query_row(
            "SELECT trust_state FROM sync_devices WHERE device_id = ?1",
            params![&canonical_from],
            |r| r.get(0),
        )
        .optional()?;
    if peer_trust.as_deref() != Some("trusted") {
        return Err(StorageError::InvalidInput(
            "sync rejected: sending device is untrusted or revoked".to_owned(),
        ));
    }

    let mut report = AppliedBatchReport::default();

    for raw_change in changes {
        let mut change = raw_change.clone();
        change.change_id = parse_uuid_canonical(&change.change_id, "change_id")
            .map_err(StorageError::InvalidInput)?;
        change.entity_id = parse_uuid_canonical(&change.entity_id, "entity_id")
            .map_err(StorageError::InvalidInput)?;
        change.origin_device_id =
            parse_uuid_canonical(&change.origin_device_id, "origin_device_id")
                .map_err(StorageError::InvalidInput)?;

        if change.created_at_ms < 0 {
            return Err(StorageError::InvalidInput(
                "negative change created_at_ms rejected".to_owned(),
            ));
        }

        // Check duplicate change_id OR replay/equivocation on (origin_device_id, origin_seq).
        let seen_by_id: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM sync_seen_changes WHERE change_id = ?1 LIMIT 1",
                params![&change.change_id],
                |r| r.get(0),
            )
            .optional()?;
        if seen_by_id.is_some() {
            report.duplicate_count += 1;
            continue;
        }

        let seq_i64 = i64::try_from(change.origin_seq)
            .map_err(|_| StorageError::InvalidInput("origin_seq overflow".to_owned()))?;
        let existing_for_seq: Option<String> = tx
            .query_row(
                "SELECT change_id FROM sync_seen_changes WHERE origin_device_id = ?1 AND origin_seq = ?2 LIMIT 1",
                params![&change.origin_device_id, seq_i64],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(prev_change_id) = existing_for_seq {
            if prev_change_id == change.change_id {
                report.duplicate_count += 1;
                continue;
            }
            return Err(StorageError::InvalidInput(
                "rejected equivocating change_id reusing existing origin sequence counter"
                    .to_owned(),
            ));
        }

        // Resolve expected origin signing pubkey & enforce revocation/anti-spoofing policy.
        let mut new_known_origin = false;
        let expected_pubkey: Option<Vec<u8>> =
            if change.origin_device_id == local_identity.device_id {
                Some(local_identity.signing_public_key.to_vec())
            } else if let Some((peer_sig_pub, trust)) = tx
                .query_row(
                    "SELECT signing_pubkey, trust_state FROM sync_devices WHERE device_id = ?1",
                    params![&change.origin_device_id],
                    |r| Ok((r.get::<_, Vec<u8>>(0)?, r.get::<_, String>(1)?)),
                )
                .optional()?
            {
                if trust != "trusted" {
                    return Err(StorageError::InvalidInput(
                        "rejected sync change authored by revoked device".to_owned(),
                    ));
                }
                Some(peer_sig_pub)
            } else if let Some(pinned_pub) = tx
                .query_row(
                    "SELECT signing_pubkey FROM sync_known_origins WHERE device_id = ?1",
                    params![&change.origin_device_id],
                    |r| r.get::<_, Vec<u8>>(0),
                )
                .optional()?
            {
                Some(pinned_pub)
            } else {
                new_known_origin = true;
                None
            };

        verify_signed_change(&change, expected_pubkey.as_deref())
            .map_err(StorageError::InvalidInput)?;

        if new_known_origin {
            tx.execute(
                "INSERT INTO sync_known_origins (device_id, signing_pubkey, learned_from_device_id, first_seen_at_ms)
                 VALUES (?1, ?2, ?3, ?4)",
                params![
                    &change.origin_device_id,
                    &change.origin_signing_pubkey,
                    &canonical_from,
                    now,
                ],
            )?;
        }

        persist_signed_change_in_tx(&tx, &change, Some(&canonical_from), now)?;

        let applied_outcome = apply_verified_change_causally(&tx, &change, now)?;
        match applied_outcome {
            CausalApplyResult::Applied => {
                report.applied_count += 1;
                report.promises_changed = true;
            }
            CausalApplyResult::DuplicateNoOp => {
                report.duplicate_count += 1;
            }
            CausalApplyResult::StaleIgnored => {
                report.stale_count += 1;
            }
            CausalApplyResult::ConflictRecorded => {
                report.conflicts_detected += 1;
            }
        }
    }

    report.acked_heads = compute_heads_in_tx(&tx)?;
    tx.commit()?;
    Ok(report)
}

fn compute_heads_in_tx(tx: &Transaction<'_>) -> Result<BTreeMap<String, u64>, StorageError> {
    let mut stmt = tx.prepare(
        "SELECT origin_device_id, MAX(origin_seq) FROM sync_seen_changes GROUP BY origin_device_id",
    )?;
    let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
    let mut map = BTreeMap::new();
    for r in rows {
        let (dev, seq_i64) = r?;
        if let Ok(seq) = u64::try_from(seq_i64) {
            map.insert(dev, seq);
        }
    }
    Ok(map)
}

enum CausalApplyResult {
    Applied,
    DuplicateNoOp,
    StaleIgnored,
    ConflictRecorded,
}

fn load_active_promise_with_vv(
    tx: &Transaction<'_>,
    entity_id: &str,
) -> Result<Option<(Promise, VersionVector, String)>, StorageError> {
    let sql = format!(
        "SELECT {PROMISE_COLUMNS}, sync_version, COALESCE(last_origin_device_id, '') FROM promises WHERE id = ?1"
    );
    let row = tx
        .query_row(&sql, params![entity_id], |r| {
            let promise = map_promise_row(r)?;
            let vv_raw: String = r.get(17)?;
            let origin: String = r.get(18)?;
            Ok((promise, vv_raw, origin))
        })
        .optional()?;

    match row {
        Some((promise, vv_raw, origin)) => {
            let vv = VersionVector::parse_json(&vv_raw).map_err(StorageError::InvalidInput)?;
            Ok(Some((promise, vv, origin)))
        }
        None => Ok(None),
    }
}

fn load_tombstone_with_vv(
    tx: &Transaction<'_>,
    entity_id: &str,
) -> Result<Option<(VersionVector, String, i64)>, StorageError> {
    let row: Option<(String, String, i64)> = tx
        .query_row(
            "SELECT sync_version, origin_device_id, deleted_at_ms FROM sync_tombstones WHERE entity_id = ?1",
            params![entity_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    match row {
        Some((vv_raw, origin, deleted_at_ms)) => {
            let vv = VersionVector::parse_json(&vv_raw).map_err(StorageError::InvalidInput)?;
            Ok(Some((vv, origin, deleted_at_ms)))
        }
        None => Ok(None),
    }
}

fn apply_verified_change_causally(
    tx: &Transaction<'_>,
    change: &SignedSyncChange,
    now: i64,
) -> Result<CausalApplyResult, StorageError> {
    // 1. Check whether an unresolved conflict already exists for this entity.
    let unresolved_row: Option<(String, String, String)> = tx
        .query_row(
            "SELECT id, local_version_json, remote_version_json FROM sync_conflicts
             WHERE entity_id = ?1 AND status = 'unresolved' LIMIT 1",
            params![&change.entity_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    if let Some((conflict_id, local_vv_json, remote_vv_json)) = unresolved_row {
        let local_vv =
            VersionVector::parse_json(&local_vv_json).map_err(StorageError::InvalidInput)?;
        let remote_vv =
            VersionVector::parse_json(&remote_vv_json).map_err(StorageError::InvalidInput)?;
        let envelope = local_vv
            .join(&remote_vv)
            .map_err(StorageError::InvalidInput)?;

        match change.version_vector.compare(&envelope) {
            CausalOrdering::Greater => {
                // Another device (e.g. resolving peer) superseded both branches of the conflict cleanly!
                tx.execute(
                    "UPDATE sync_conflicts
                     SET status = 'resolved', resolution_choice = 'remote_superseded',
                         resolved_at_ms = ?2, resolved_change_id = ?3
                     WHERE id = ?1",
                    params![&conflict_id, now, &change.change_id],
                )?;
                return apply_change_unconditionally_in_tx(tx, change, None, now)
                    .map(|_| CausalApplyResult::Applied);
            }
            CausalOrdering::Equal | CausalOrdering::Less => {
                return Ok(CausalApplyResult::DuplicateNoOp);
            }
            CausalOrdering::Concurrent => {
                if change.version_vector.compare(&remote_vv) == CausalOrdering::Greater {
                    let remote_snapshot = snapshot_from_change(change);
                    let remote_snap_json = serde_json::to_string(&remote_snapshot)
                        .map_err(|e| StorageError::InvalidInput(e.to_string()))?;
                    let next_remote_vv_json = change.version_vector.to_canonical_json();
                    let local_live = load_active_promise_with_vv(tx, &change.entity_id)?.is_some();
                    let next_kind = match (local_live, change.op_type) {
                        (true, SyncOpType::Upsert) => SyncConflictKind::UpdateVsUpdate,
                        (true, SyncOpType::Tombstone) => SyncConflictKind::UpdateVsDelete,
                        (false, SyncOpType::Upsert) => SyncConflictKind::DeleteVsUpdate,
                        (false, SyncOpType::Tombstone) => SyncConflictKind::DeleteVsUpdate,
                    };
                    tx.execute(
                        "UPDATE sync_conflicts
                         SET conflict_kind = ?2, remote_version_json = ?3, remote_snapshot_json = ?4,
                             remote_origin_device_id = ?5, remote_change_id = ?6, remote_updated_at_ms = ?7
                         WHERE id = ?1",
                        params![
                            &conflict_id,
                            next_kind.as_str(),
                            &next_remote_vv_json,
                            &remote_snap_json,
                            &change.origin_device_id,
                            &change.change_id,
                            change.created_at_ms,
                        ],
                    )?;
                }
                return Ok(CausalApplyResult::ConflictRecorded);
            }
        }
    }

    // 2. Normal causal state inspection against local live promise or tombstone.
    let active_local = load_active_promise_with_vv(tx, &change.entity_id)?;
    if let Some((local_promise, local_vv, local_origin)) = active_local {
        return match change.version_vector.compare(&local_vv) {
            CausalOrdering::Equal => Ok(CausalApplyResult::DuplicateNoOp),
            CausalOrdering::Less => Ok(CausalApplyResult::StaleIgnored),
            CausalOrdering::Greater => {
                apply_change_unconditionally_in_tx(tx, change, Some(&local_promise), now)?;
                Ok(CausalApplyResult::Applied)
            }
            CausalOrdering::Concurrent => {
                let kind = match change.op_type {
                    SyncOpType::Upsert => SyncConflictKind::UpdateVsUpdate,
                    SyncOpType::Tombstone => SyncConflictKind::UpdateVsDelete,
                };
                let local_snapshot = ConflictSnapshot {
                    deleted: false,
                    promise: Some(PromiseSyncPayload::from_promise(&local_promise)),
                    version_vector: local_vv.clone(),
                    origin_device_id: if local_origin.is_empty() {
                        local_promise.id.clone()
                    } else {
                        local_origin
                    },
                    updated_at_ms: local_promise.updated_at_ms,
                };
                let remote_snapshot = snapshot_from_change(change);
                insert_conflict_in_tx(
                    tx,
                    change,
                    kind,
                    &local_vv,
                    &local_snapshot,
                    &remote_snapshot,
                    now,
                )?;
                Ok(CausalApplyResult::ConflictRecorded)
            }
        };
    }

    if let Some((tomb_vv, tomb_origin, tomb_deleted_at_ms)) =
        load_tombstone_with_vv(tx, &change.entity_id)?
    {
        return match change.version_vector.compare(&tomb_vv) {
            CausalOrdering::Equal => Ok(CausalApplyResult::DuplicateNoOp),
            CausalOrdering::Less => Ok(CausalApplyResult::StaleIgnored),
            CausalOrdering::Greater => {
                apply_change_unconditionally_in_tx(tx, change, None, now)?;
                Ok(CausalApplyResult::Applied)
            }
            CausalOrdering::Concurrent => {
                if change.op_type == SyncOpType::Tombstone {
                    // Concurrent delete + delete cleanly coalesces tombstones without conflict UI noise.
                    let joined = tomb_vv
                        .join(&change.version_vector)
                        .map_err(StorageError::InvalidInput)?;
                    tx.execute(
                        "UPDATE sync_tombstones SET sync_version = ?2 WHERE entity_id = ?1",
                        params![&change.entity_id, joined.to_canonical_json()],
                    )?;
                    return Ok(CausalApplyResult::DuplicateNoOp);
                }
                let local_snapshot = ConflictSnapshot {
                    deleted: true,
                    promise: None,
                    version_vector: tomb_vv.clone(),
                    origin_device_id: tomb_origin,
                    updated_at_ms: tomb_deleted_at_ms,
                };
                let remote_snapshot = snapshot_from_change(change);
                insert_conflict_in_tx(
                    tx,
                    change,
                    SyncConflictKind::DeleteVsUpdate,
                    &tomb_vv,
                    &local_snapshot,
                    &remote_snapshot,
                    now,
                )?;
                Ok(CausalApplyResult::ConflictRecorded)
            }
        };
    }

    // 3. Brand new entity: check import_fingerprint uniqueness before inserting so concurrent imports
    // on two unconnected devices never fail with SQLite UNIQUE constraint error.
    if change.op_type == SyncOpType::Upsert
        && let Some(payload) = &change.payload
        && let Some(fp) = payload.import_fingerprint.as_deref()
    {
        let existing_fp_id: Option<String> = tx
            .query_row(
                "SELECT id FROM promises WHERE import_fingerprint = ?1 AND id != ?2 LIMIT 1",
                params![fp, &change.entity_id],
                |r| r.get(0),
            )
            .optional()?;
        if existing_fp_id.is_some() {
            return Ok(CausalApplyResult::DuplicateNoOp);
        }
    }

    apply_change_unconditionally_in_tx(tx, change, None, now)?;
    Ok(CausalApplyResult::Applied)
}

fn snapshot_from_change(change: &SignedSyncChange) -> ConflictSnapshot {
    ConflictSnapshot {
        deleted: change.op_type == SyncOpType::Tombstone,
        promise: change.payload.clone(),
        version_vector: change.version_vector.clone(),
        origin_device_id: change.origin_device_id.clone(),
        updated_at_ms: change
            .payload
            .as_ref()
            .map(|p| p.updated_at_ms)
            .unwrap_or(change.created_at_ms),
    }
}

fn insert_conflict_in_tx(
    tx: &Transaction<'_>,
    change: &SignedSyncChange,
    kind: SyncConflictKind,
    local_vv: &VersionVector,
    local_snapshot: &ConflictSnapshot,
    remote_snapshot: &ConflictSnapshot,
    now: i64,
) -> Result<(), StorageError> {
    let conflict_id = Uuid::now_v7().hyphenated().to_string();
    let local_snap_json = serde_json::to_string(local_snapshot).map_err(|e| {
        StorageError::InvalidInput(format!("serialize local conflict snapshot: {e}"))
    })?;
    let remote_snap_json = serde_json::to_string(remote_snapshot).map_err(|e| {
        StorageError::InvalidInput(format!("serialize remote conflict snapshot: {e}"))
    })?;
    tx.execute(
        "INSERT INTO sync_conflicts (
            id, entity_id, conflict_kind, local_version_json, remote_version_json,
            local_snapshot_json, remote_snapshot_json, local_origin_device_id,
            remote_origin_device_id, remote_change_id, local_updated_at_ms, remote_updated_at_ms,
            status, created_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, 'unresolved', ?13)",
        params![
            &conflict_id,
            &change.entity_id,
            kind.as_str(),
            local_vv.to_canonical_json(),
            change.version_vector.to_canonical_json(),
            &local_snap_json,
            &remote_snap_json,
            &local_snapshot.origin_device_id,
            &remote_snapshot.origin_device_id,
            &change.change_id,
            local_snapshot.updated_at_ms,
            remote_snapshot.updated_at_ms,
            now,
        ],
    )?;
    Ok(())
}

fn apply_change_unconditionally_in_tx(
    tx: &Transaction<'_>,
    change: &SignedSyncChange,
    existing_local: Option<&Promise>,
    _now: i64,
) -> Result<(), StorageError> {
    match change.op_type {
        SyncOpType::Upsert => {
            let payload = change.payload.as_ref().ok_or_else(|| {
                StorageError::InvalidInput("upsert missing promise payload".to_owned())
            })?;
            let local_snooze = existing_local.and_then(|p| p.snoozed_until_ms);
            let local = payload
                .clone()
                .into_local_promise(local_snooze)
                .map_err(StorageError::InvalidInput)?;

            // Check duplicate import_fingerprint before applying new/different fingerprint cleanly.
            let final_fp = if let Some(fp) = local.import_fingerprint.as_deref() {
                let conflict_fp: Option<String> = tx
                    .query_row(
                        "SELECT id FROM promises WHERE import_fingerprint = ?1 AND id != ?2 LIMIT 1",
                        params![fp, &local.id],
                        |r| r.get(0),
                    )
                    .optional()?;
                if conflict_fp.is_some() {
                    None
                } else {
                    Some(fp.to_owned())
                }
            } else {
                None
            };

            let vv_json = change.version_vector.to_canonical_json();
            let seq_i64 = i64::try_from(change.origin_seq).unwrap_or(i64::MAX);

            tx.execute(
                "INSERT INTO promises (
                    id, action_text, counterparty, owner, raw_input, source_type, source_ref,
                    due_at_ms, due_timezone, due_confidence, status, created_at_ms, updated_at_ms,
                    completed_at_ms, snoozed_until_ms, due_has_time, import_fingerprint,
                    sync_version, last_origin_device_id, last_origin_seq
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)
                 ON CONFLICT(id) DO UPDATE SET
                    action_text = excluded.action_text,
                    counterparty = excluded.counterparty,
                    owner = excluded.owner,
                    raw_input = excluded.raw_input,
                    source_type = excluded.source_type,
                    source_ref = excluded.source_ref,
                    due_at_ms = excluded.due_at_ms,
                    due_timezone = excluded.due_timezone,
                    due_confidence = excluded.due_confidence,
                    status = excluded.status,
                    created_at_ms = excluded.created_at_ms,
                    updated_at_ms = excluded.updated_at_ms,
                    completed_at_ms = excluded.completed_at_ms,
                    snoozed_until_ms = excluded.snoozed_until_ms,
                    due_has_time = excluded.due_has_time,
                    import_fingerprint = excluded.import_fingerprint,
                    sync_version = excluded.sync_version,
                    last_origin_device_id = excluded.last_origin_device_id,
                    last_origin_seq = excluded.last_origin_seq",
                params![
                    &local.id,
                    &local.action_text,
                    &local.counterparty,
                    local.owner.as_str(),
                    &local.raw_input,
                    local.source_type.as_str(),
                    &local.source_ref,
                    local.due_at_ms,
                    &local.due_timezone,
                    local.due_confidence.as_str(),
                    local.status.as_str(),
                    local.created_at_ms,
                    local.updated_at_ms,
                    local.completed_at_ms,
                    local.snoozed_until_ms,
                    i64::from(local.due_has_time),
                    &final_fp,
                    &vv_json,
                    &change.origin_device_id,
                    seq_i64,
                ],
            )?;

            tx.execute(
                "DELETE FROM sync_tombstones WHERE entity_id = ?1",
                params![&local.id],
            )?;

            let schedule_changed = match existing_local {
                None => true,
                Some(prev) => {
                    prev.status != local.status
                        || prev.due_at_ms != local.due_at_ms
                        || prev.due_has_time != local.due_has_time
                        || prev.due_timezone != local.due_timezone
                }
            };
            if schedule_changed {
                tx.execute(
                    "DELETE FROM promise_reminders WHERE promise_id = ?1",
                    params![&local.id],
                )?;
            }
        }
        SyncOpType::Tombstone => {
            tx.execute(
                "DELETE FROM promises WHERE id = ?1",
                params![&change.entity_id],
            )?;
            let vv_json = change.version_vector.to_canonical_json();
            let seq_i64 = i64::try_from(change.origin_seq).unwrap_or(i64::MAX);
            let retained_until = change.created_at_ms.saturating_add(TOMBSTONE_RETENTION_MS);
            tx.execute(
                "INSERT INTO sync_tombstones (
                    entity_id, sync_version, origin_device_id, origin_seq, deleted_at_ms, signature, retained_until_ms
                 ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(entity_id) DO UPDATE SET
                    sync_version = excluded.sync_version,
                    origin_device_id = excluded.origin_device_id,
                    origin_seq = excluded.origin_seq,
                    deleted_at_ms = excluded.deleted_at_ms,
                    signature = excluded.signature,
                    retained_until_ms = excluded.retained_until_ms",
                params![
                    &change.entity_id,
                    &vv_json,
                    &change.origin_device_id,
                    seq_i64,
                    change.created_at_ms,
                    &change.signature,
                    retained_until,
                ],
            )?;
        }
    }
    Ok(())
}

/// Lists all unresolved conflicts ordered newest first with resolved peer display names.
pub fn list_unresolved_conflicts(
    conn: &Connection,
) -> Result<Vec<SyncConflictRecord>, StorageError> {
    let mut name_map: HashMap<String, String> = HashMap::new();
    if let Ok(Some((local_id, local_name, _, _, _))) = load_local_identity_public_info(conn) {
        name_map.insert(local_id, local_name);
    }
    for dev in list_sync_devices(conn)? {
        name_map.insert(dev.info.device_id.clone(), dev.info.device_name.clone());
    }

    let mut stmt = conn.prepare(
        "SELECT id, entity_id, conflict_kind, local_snapshot_json, remote_snapshot_json,
                local_origin_device_id, remote_origin_device_id, remote_change_id, created_at_ms, status
         FROM sync_conflicts
         WHERE status = 'unresolved'
         ORDER BY created_at_ms DESC",
    )?;
    let rows = stmt.query_map([], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, String>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, String>(7)?,
            r.get::<_, i64>(8)?,
            r.get::<_, String>(9)?,
        ))
    })?;

    let mut out = Vec::new();
    for row in rows {
        let (
            id,
            entity_id,
            kind_raw,
            local_json,
            remote_json,
            local_origin,
            remote_origin,
            remote_change_id,
            created_at_ms,
            status,
        ) = row?;

        let conflict_kind =
            SyncConflictKind::parse(&kind_raw).map_err(StorageError::InvalidInput)?;
        let local_snapshot: ConflictSnapshot = serde_json::from_str(&local_json).map_err(|e| {
            StorageError::InvalidInput(format!("corrupt local conflict snapshot: {e}"))
        })?;
        let remote_snapshot: ConflictSnapshot =
            serde_json::from_str(&remote_json).map_err(|e| {
                StorageError::InvalidInput(format!("corrupt remote conflict snapshot: {e}"))
            })?;

        let differing_fields = compute_snapshot_diffs(&local_snapshot, &remote_snapshot);
        let local_device_name = name_map
            .get(&local_origin)
            .cloned()
            .unwrap_or_else(|| "This device".to_owned());
        let remote_device_name = name_map
            .get(&remote_origin)
            .cloned()
            .unwrap_or_else(|| "Paired device".to_owned());

        out.push(SyncConflictRecord {
            id,
            entity_id,
            conflict_kind,
            local_snapshot,
            remote_snapshot,
            local_device_name,
            remote_device_name,
            differing_fields,
            remote_change_id,
            created_at_ms,
            status,
        });
    }
    Ok(out)
}

fn compute_snapshot_diffs(local: &ConflictSnapshot, remote: &ConflictSnapshot) -> Vec<String> {
    if local.deleted != remote.deleted {
        return vec!["deletedState".to_owned()];
    }
    match (&local.promise, &remote.promise) {
        (Some(a), Some(b)) => a.differing_fields(b),
        _ => vec!["state".to_owned()],
    }
}

/// Resolves an unresolved conflict atomically: joins both version vectors, increments this device's
/// sequence, writes the chosen or manually merged promise/tombstone + signed change, and only then
/// marks the conflict `'resolved'`.
pub fn resolve_sync_conflict(
    conn: &mut Connection,
    identity: &LocalSyncIdentity,
    req: ResolveConflictRequest,
) -> Result<Option<Promise>, StorageError> {
    let conflict_id = parse_uuid_canonical(&req.conflict_id, "conflict_id")
        .map_err(StorageError::InvalidInput)?;
    let now = now_unix_ms();

    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let row: Option<(String, String, String, String)> = tx
        .query_row(
            "SELECT entity_id, local_snapshot_json, remote_snapshot_json, status
             FROM sync_conflicts WHERE id = ?1",
            params![&conflict_id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
        )
        .optional()?;

    let Some((entity_id, local_json, remote_json, status)) = row else {
        return Err(StorageError::SyncConflictError(
            "Requested conflict record does not exist.".to_owned(),
        ));
    };
    if status != "unresolved" {
        return Err(StorageError::SyncConflictError(
            "This conflict was already resolved.".to_owned(),
        ));
    }

    let local_snap: ConflictSnapshot = serde_json::from_str(&local_json)
        .map_err(|e| StorageError::SyncConflictError(format!("invalid local snapshot: {e}")))?;
    let remote_snap: ConflictSnapshot = serde_json::from_str(&remote_json)
        .map_err(|e| StorageError::SyncConflictError(format!("invalid remote snapshot: {e}")))?;

    let (actor, prev_seq) = require_sync_actor_if_enabled(&tx, Some(identity))?
        .ok_or_else(|| StorageError::SyncIdentityUnavailable("sync_metadata_missing".to_owned()))?;
    let next_seq = prev_seq
        .checked_add(1)
        .ok_or_else(|| StorageError::InvalidInput("local sequence overflow".to_owned()))?;

    let mut joined_vv = local_snap
        .version_vector
        .join(&remote_snap.version_vector)
        .map_err(StorageError::InvalidInput)?;
    joined_vv
        .advance_to(&actor.device_id, next_seq)
        .map_err(StorageError::InvalidInput)?;

    let (op_type, resolved_payload, choice_label): (
        SyncOpType,
        Option<PromiseSyncPayload>,
        &'static str,
    ) = match req.choice {
        ConflictResolutionChoice::KeepLocal => {
            if local_snap.deleted {
                (SyncOpType::Tombstone, None, "keep_local_delete")
            } else {
                let mut p = local_snap.promise.clone().ok_or_else(|| {
                    StorageError::SyncConflictError("missing local snapshot payload".to_owned())
                })?;
                p.updated_at_ms = now.max(p.updated_at_ms).max(p.created_at_ms);
                (SyncOpType::Upsert, Some(p), "keep_local")
            }
        }
        ConflictResolutionChoice::UseRemote => {
            if remote_snap.deleted {
                (SyncOpType::Tombstone, None, "use_remote_delete")
            } else {
                let mut p = remote_snap.promise.clone().ok_or_else(|| {
                    StorageError::SyncConflictError("missing remote snapshot payload".to_owned())
                })?;
                p.updated_at_ms = now.max(p.updated_at_ms).max(p.created_at_ms);
                (SyncOpType::Upsert, Some(p), "use_remote")
            }
        }
        ConflictResolutionChoice::ManualMerge => {
            let merge = req.merged.ok_or_else(|| {
                StorageError::SyncConflictError(
                    "manual merge requires merged fields or delete confirmation".to_owned(),
                )
            })?;
            if merge.delete_promise {
                (SyncOpType::Tombstone, None, "manual_merge_delete")
            } else {
                let base = local_snap
                    .promise
                    .as_ref()
                    .or(remote_snap.promise.as_ref())
                    .cloned()
                    .ok_or_else(|| {
                        StorageError::SyncConflictError(
                            "no promise template available for manual merge".to_owned(),
                        )
                    })?;

                let mut merged = base;
                if let Some(txt) = merge.action_text {
                    merged.action_text = txt;
                }
                if let Some(cp_opt) = merge.counterparty {
                    merged.counterparty = cp_opt;
                }
                if let Some(owner) = merge.owner {
                    merged.owner = owner;
                }
                if let Some(due_opt) = merge.due_at_ms {
                    merged.due_at_ms = due_opt;
                    if due_opt.is_none() {
                        merged.due_has_time = false;
                        merged.due_confidence = DueConfidence::None;
                    } else if merged.due_confidence == DueConfidence::None {
                        merged.due_confidence = DueConfidence::Exact;
                    }
                }
                if let Some(has_time) = merge.due_has_time {
                    merged.due_has_time = merged.due_at_ms.is_some() && has_time;
                }
                if let Some(tz) = merge.due_timezone {
                    merged.due_timezone = tz;
                }
                if let Some(conf) = merge.due_confidence {
                    merged.due_confidence = conf;
                }
                if let Some(st) = merge.status {
                    merged.status = st;
                    merged.completed_at_ms = match st {
                        PromiseStatus::Done => Some(merged.completed_at_ms.unwrap_or(now)),
                        PromiseStatus::Open | PromiseStatus::Cancelled => None,
                    };
                }
                merged.updated_at_ms = now.max(merged.updated_at_ms).max(merged.created_at_ms);
                merged.source_ref = sanitize_sync_source_ref(merged.source_ref.as_deref());
                merged
                    .normalize_and_validate()
                    .map_err(StorageError::InvalidInput)?;
                (SyncOpType::Upsert, Some(merged), "manual_merge")
            }
        }
    };

    let change_id = Uuid::now_v7().hyphenated().to_string();
    let signed = actor.sign_sync_change(
        &change_id,
        &entity_id,
        next_seq,
        op_type,
        &joined_vv,
        resolved_payload.as_ref(),
        now,
    )?;

    persist_signed_change_in_tx(&tx, &signed, None, now)?;

    let existing_local = load_active_promise_with_vv(&tx, &entity_id)?.map(|(p, _, _)| p);
    apply_change_unconditionally_in_tx(&tx, &signed, existing_local.as_ref(), now)?;

    let seq_i64 = i64::try_from(next_seq).unwrap_or(i64::MAX);
    tx.execute(
        "UPDATE sync_metadata SET next_local_seq = ?1, updated_at_ms = ?2 WHERE id = 1",
        params![seq_i64, now],
    )?;

    tx.execute(
        "UPDATE sync_conflicts
         SET status = 'resolved', resolution_choice = ?2, resolved_at_ms = ?3, resolved_change_id = ?4
         WHERE id = ?1",
        params![&conflict_id, choice_label, now, &change_id],
    )?;

    let resolved_promise = if op_type == SyncOpType::Upsert {
        load_active_promise_with_vv(&tx, &entity_id)?.map(|(p, _, _)| p)
    } else {
        None
    };

    tx.commit()?;
    Ok(resolved_promise)
}

/// Conservatively retires expired tombstones ONLY after ALL active trusted devices have acknowledged
/// past the tombstone's origin sequence (never retiring while any trusted peer could resurrect history).
pub fn retire_acknowledged_tombstones(
    conn: &mut Connection,
    now_ms: i64,
) -> Result<usize, StorageError> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let trusted_peers: Vec<String> = {
        let mut stmt =
            tx.prepare("SELECT device_id FROM sync_devices WHERE trust_state = 'trusted'")?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };

    if trusted_peers.is_empty() {
        return Ok(0);
    }

    let candidates: Vec<(String, String, i64)> = {
        let mut stmt = tx.prepare(
            "SELECT entity_id, origin_device_id, origin_seq FROM sync_tombstones WHERE retained_until_ms <= ?1",
        )?;
        let rows = stmt.query_map(params![now_ms], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        let mut out = Vec::new();
        for r in rows {
            out.push(r?);
        }
        out
    };

    let mut retired = 0usize;
    for (entity_id, origin_id, origin_seq) in candidates {
        let mut all_acked = true;
        for peer_id in &trusted_peers {
            if peer_id == &origin_id {
                continue;
            }
            let acked: Option<i64> = tx
                .query_row(
                    "SELECT acked_seq FROM sync_peer_heads WHERE peer_device_id = ?1 AND origin_device_id = ?2",
                    params![peer_id, &origin_id],
                    |r| r.get(0),
                )
                .optional()?;
            if acked.unwrap_or(0) < origin_seq {
                all_acked = false;
                break;
            }
        }
        if all_acked {
            retired += tx.execute(
                "DELETE FROM sync_tombstones WHERE entity_id = ?1",
                params![&entity_id],
            )?;
        }
    }

    tx.commit()?;
    Ok(retired)
}
