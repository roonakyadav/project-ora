use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::domain::sync::{MAX_VERSION_VECTOR_ENTRIES, parse_uuid_canonical};
use crate::domain::{SignedSyncChange, SyncOpType};
use crate::storage::sync_repository::MAX_SYNC_BATCH_CHANGES;
use crate::sync::crypto::{MAX_WIRE_PLAINTEXT_BYTES, verify_signed_change};

pub const SYNC_WIRE_PROTOCOL_VERSION: u16 = 1;

const FORBIDDEN_SECRET_KEYS: &[&str] = &[
    "master_key",
    "masterkey",
    "sqlcipher_key",
    "sqlcipherkey",
    "raw_master_key",
    "noise_static_secret",
    "signing_secret",
    "device_identity_secret",
    "pairing_secret",
    "passphrase",
];

/// Encrypted identity attestation exchanged inside Noise `XXpsk3` msg 2 & msg 3.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairIdentityProofMsg {
    pub protocol_version: u16,
    pub device_id: String,
    pub device_name: String,
    pub signing_pubkey: Vec<u8>,
    pub sync_port: u16,
    pub proof_sig: Vec<u8>,
}

/// Encrypted server-to-client readiness ack verifying Responder accepted Noise_XXpsk3 Msg 3 + PSK.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairReadyMsg {
    pub protocol_version: u16,
    pub ready: bool,
}

/// Mutual explicit SAS confirmation message sent over Noise `XXpsk3` transport mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PairApprovalMsg {
    pub protocol_version: u16,
    pub approved: bool,
}

/// Application-layer authenticated replication messages inside Noise `IK` transport mode.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SyncMessage {
    Hello {
        protocol_version: u16,
        device_id: String,
        device_name: String,
        sync_port: u16,
        have_heads: BTreeMap<String, u64>,
        timestamp_ms: i64,
    },
    ChangeBatch {
        batch_index: u32,
        changes: Vec<SignedSyncChange>,
        has_more: bool,
    },
    BatchAck {
        batch_index: u32,
        acked_heads: BTreeMap<String, u64>,
        applied_count: usize,
        conflicts_detected: usize,
    },
    Error {
        code: String,
        message: String,
    },
    Done,
}

pub fn encode_wire_json<T: Serialize>(msg: &T) -> Result<Vec<u8>, String> {
    let bytes = serde_json::to_vec(msg).map_err(|e| format!("wire serialization failed: {e}"))?;
    if bytes.len() > MAX_WIRE_PLAINTEXT_BYTES {
        return Err(format!(
            "serialized wire message ({} bytes) exceeds packet budget ({MAX_WIRE_PLAINTEXT_BYTES})",
            bytes.len()
        ));
    }
    Ok(bytes)
}

pub fn decode_wire_json<T: for<'de> Deserialize<'de>>(bytes: &[u8]) -> Result<T, String> {
    if bytes.is_empty() || bytes.len() > MAX_WIRE_PLAINTEXT_BYTES {
        return Err("inbound plaintext message length out of allowed range".to_owned());
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| "inbound sync frame contains invalid UTF-8".to_owned())?;
    let value: serde_json::Value =
        serde_json::from_str(text).map_err(|e| format!("malformed sync JSON payload: {e}"))?;
    reject_forbidden_secret_fields(&value)?;
    serde_json::from_value(value).map_err(|e| format!("invalid sync message schema: {e}"))
}

fn reject_forbidden_secret_fields(value: &serde_json::Value) -> Result<(), String> {
    match value {
        serde_json::Value::Object(map) => {
            for (k, v) in map {
                let lower = k.trim().to_ascii_lowercase();
                if FORBIDDEN_SECRET_KEYS.iter().any(|&bad| lower == bad) {
                    return Err(format!(
                        "security violation: forbidden key material field '{k}' rejected on sync wire"
                    ));
                }
                reject_forbidden_secret_fields(v)?;
            }
            Ok(())
        }
        serde_json::Value::Array(items) => {
            for item in items {
                reject_forbidden_secret_fields(item)?;
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

pub fn validate_have_heads(heads: &BTreeMap<String, u64>) -> Result<BTreeMap<String, u64>, String> {
    if heads.len() > MAX_VERSION_VECTOR_ENTRIES {
        return Err("have_heads exceeds maximum known origin device limit".to_owned());
    }
    let mut clean = BTreeMap::new();
    for (dev, &seq) in heads {
        let canonical = parse_uuid_canonical(dev, "have_heads origin_device_id")?;
        if seq == 0 {
            return Err("have_heads counters must be >= 1".to_owned());
        }
        if clean.insert(canonical, seq).is_some() {
            return Err("duplicate canonical origin_device_id in have_heads".to_owned());
        }
    }
    Ok(clean)
}

pub fn validate_sync_message(msg: &SyncMessage) -> Result<(), String> {
    match msg {
        SyncMessage::Hello {
            protocol_version,
            device_id,
            device_name,
            sync_port,
            have_heads,
            ..
        } => {
            if *protocol_version != SYNC_WIRE_PROTOCOL_VERSION {
                return Err(format!(
                    "unsupported sync protocol version {protocol_version} (expected {SYNC_WIRE_PROTOCOL_VERSION})"
                ));
            }
            let _ = parse_uuid_canonical(device_id, "hello.device_id")?;
            crate::domain::sync::normalize_device_name(device_name)?;
            if *sync_port == 0 {
                return Err("hello.sync_port must be >= 1".to_owned());
            }
            let _ = validate_have_heads(have_heads)?;
            Ok(())
        }
        SyncMessage::ChangeBatch { changes, .. } => {
            if changes.len() > MAX_SYNC_BATCH_CHANGES {
                return Err(format!(
                    "incoming batch contains {} changes (max allowed {MAX_SYNC_BATCH_CHANGES})",
                    changes.len()
                ));
            }
            for change in changes {
                validate_wire_change(change)?;
            }
            Ok(())
        }
        SyncMessage::BatchAck { acked_heads, .. } => {
            let _ = validate_have_heads(acked_heads)?;
            Ok(())
        }
        SyncMessage::Error { code, message } => {
            if code.trim().is_empty() || code.len() > 64 || message.len() > 256 {
                return Err("malformed SyncError payload".to_owned());
            }
            Ok(())
        }
        SyncMessage::Done => Ok(()),
    }
}

pub fn validate_wire_change(change: &SignedSyncChange) -> Result<(), String> {
    let _ = parse_uuid_canonical(&change.change_id, "change.change_id")?;
    let _ = parse_uuid_canonical(&change.entity_id, "change.entity_id")?;
    let _ = parse_uuid_canonical(&change.origin_device_id, "change.origin_device_id")?;
    if change.origin_seq == 0 {
        return Err("change.origin_seq must be >= 1".to_owned());
    }
    change.version_vector.validate()?;
    match change.op_type {
        SyncOpType::Upsert => {
            let payload = change
                .payload
                .as_ref()
                .ok_or_else(|| "upsert change missing payload".to_owned())?;
            if payload.id != change.entity_id {
                return Err("change payload id does not match entity_id".to_owned());
            }
            let mut normalized = payload.clone();
            normalized.normalize_and_validate()?;
        }
        SyncOpType::Tombstone => {
            if change.payload.is_some() {
                return Err("tombstone change must not carry promise payload".to_owned());
            }
        }
    }
    verify_signed_change(change, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_unsupported_version_forbidden_key_fields_and_oversized_batches() {
        let secret_injection = br#"{"kind":"done","master_key":"deadbeef"}"#;
        let err = decode_wire_json::<SyncMessage>(secret_injection).unwrap_err();
        assert!(err.contains("forbidden key material"));

        let bad_utf8 = [0xff, 0xfe, 0xfd];
        assert!(decode_wire_json::<SyncMessage>(&bad_utf8).is_err());

        let hello = SyncMessage::Hello {
            protocol_version: 99,
            device_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
            device_name: "Peer".to_owned(),
            sync_port: 41234,
            have_heads: BTreeMap::new(),
            timestamp_ms: 1_770_000_000_000,
        };
        assert!(validate_sync_message(&hello).is_err());

        let too_many = SyncMessage::ChangeBatch {
            batch_index: 0,
            changes: Vec::with_capacity(MAX_SYNC_BATCH_CHANGES + 1),
            has_more: false,
        };
        if let SyncMessage::ChangeBatch {
            batch_index,
            mut changes,
            has_more,
        } = too_many
        {
            for _ in 0..=MAX_SYNC_BATCH_CHANGES {
                changes.push(SignedSyncChange {
                    change_id: "550e8400-e29b-41d4-a716-446655440001".to_owned(),
                    entity_id: "550e8400-e29b-41d4-a716-446655440002".to_owned(),
                    origin_device_id: "550e8400-e29b-41d4-a716-446655440000".to_owned(),
                    origin_seq: 1,
                    op_type: SyncOpType::Tombstone,
                    version_vector: Default::default(),
                    payload: None,
                    created_at_ms: 1,
                    origin_signing_pubkey: vec![0; 32],
                    signature: vec![0; 64],
                });
            }
            let oversized = SyncMessage::ChangeBatch {
                batch_index,
                changes,
                has_more,
            };
            assert!(validate_sync_message(&oversized).is_err());
        }
    }
}
