use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::import::MAX_FINGERPRINT_LEN;
use super::promise::{
    DueConfidence, MAX_ACTION_TEXT_LEN, MAX_COUNTERPARTY_LEN, MAX_RAW_INPUT_LEN,
    MAX_SOURCE_REF_LEN, Promise, PromiseOwner, PromiseStatus, SourceType, normalize_optional_text,
    normalize_raw_input, normalize_required_text, resolve_timezone, validate_due_ms,
};

pub const MAX_VERSION_VECTOR_ENTRIES: usize = 64;
pub const MAX_SYNC_DEVICE_NAME_LEN: usize = 80;
pub const MAX_SYNC_ENDPOINTS: usize = 12;

/// Validates any canonical UUID identifier (device ID, change ID, promise ID, conflict ID).
pub fn parse_uuid_canonical(raw: &str, label: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(format!("{label} cannot be empty"));
    }
    Uuid::parse_str(trimmed)
        .map(|u| u.hyphenated().to_string())
        .map_err(|_| format!("{label} must be a valid UUID"))
}

/// Validates a human-readable device name while rejecting control chars and overly long strings.
pub fn normalize_device_name(raw: &str) -> Result<String, String> {
    normalize_required_text("device_name", raw, MAX_SYNC_DEVICE_NAME_LEN)
}

/// Derives a safe default local device name without exposing OS credentials or full paths.
pub fn default_local_device_name() -> String {
    if let Ok(host) = std::env::var("HOSTNAME")
        && let Ok(clean) = normalize_device_name(&host)
    {
        return clean;
    }
    #[cfg(target_os = "windows")]
    if let Ok(name) = std::env::var("COMPUTERNAME")
        && let Ok(clean) = normalize_device_name(&name)
    {
        return clean;
    }
    #[cfg(unix)]
    if let Ok(content) = std::fs::read_to_string("/etc/hostname")
        && let Ok(clean) = normalize_device_name(&content)
    {
        return clean;
    }
    format!("Ora {}", std::env::consts::OS)
}

/// Strips machine-local filesystem paths before transmitting or accepting `source_ref`.
pub fn sanitize_sync_source_ref(raw: Option<&str>) -> Option<String> {
    let text = raw?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.contains('\0')
        || trimmed
            .chars()
            .any(|c| c.is_control() && !matches!(c, '\t'))
    {
        return None;
    }
    if looks_like_local_fs_path(trimmed) {
        return None;
    }
    normalize_optional_text("source_ref", Some(trimmed), MAX_SOURCE_REF_LEN)
        .ok()
        .flatten()
}

fn looks_like_local_fs_path(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    if lower.starts_with('/')
        || lower.starts_with("~/")
        || lower.starts_with("~\\")
        || lower.starts_with("\\\\")
        || lower.starts_with("file://")
    {
        return true;
    }
    let bytes = value.as_bytes();
    bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/')
}

/// Result of comparing two causal version vectors (`lhs` relative to `rhs`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CausalOrdering {
    Equal,
    Greater,
    Less,
    Concurrent,
}

/// Deterministic causal version vector keyed by originating device UUID with positive sequence numbers.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct VersionVector(pub BTreeMap<String, u64>);

impl VersionVector {
    pub fn new() -> Self {
        Self(BTreeMap::new())
    }

    pub fn from_map(map: BTreeMap<String, u64>) -> Result<Self, String> {
        let mut normalized = BTreeMap::new();
        for (raw_key, seq) in map {
            if seq == 0 {
                return Err("version vector sequence counters must be >= 1".to_owned());
            }
            let key = parse_uuid_canonical(&raw_key, "version_vector device_id")?;
            if normalized.insert(key, seq).is_some() {
                return Err("duplicate canonical device_id in version vector".to_owned());
            }
        }
        if normalized.len() > MAX_VERSION_VECTOR_ENTRIES {
            return Err("version vector exceeds maximum device entry limit".to_owned());
        }
        Ok(Self(normalized))
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.0.len() > MAX_VERSION_VECTOR_ENTRIES {
            return Err("version vector exceeds maximum device entry limit".to_owned());
        }
        for (key, &seq) in &self.0 {
            if seq == 0 {
                return Err("version vector sequence counters must be >= 1".to_owned());
            }
            let canonical = parse_uuid_canonical(key, "version_vector device_id")?;
            if &canonical != key {
                return Err("version vector key must be canonical lowercase UUID".to_owned());
            }
        }
        Ok(())
    }

    pub fn parse_json(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed == "{}" {
            return Ok(Self::new());
        }
        let parsed: BTreeMap<String, u64> = serde_json::from_str(trimmed)
            .map_err(|e| format!("invalid version vector json: {e}"))?;
        Self::from_map(parsed)
    }

    pub fn to_canonical_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "{}".to_owned())
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub fn get(&self, device_id: &str) -> u64 {
        self.0.get(device_id).copied().unwrap_or(0)
    }

    /// Sets `device_id` to `seq` (typically the device's newly allocated monotonic sequence number).
    pub fn advance_to(&mut self, device_id: &str, seq: u64) -> Result<(), String> {
        if seq == 0 {
            return Err("version vector counter must be >= 1".to_owned());
        }
        let canonical = parse_uuid_canonical(device_id, "device_id")?;
        if !self.0.contains_key(&canonical) && self.0.len() >= MAX_VERSION_VECTOR_ENTRIES {
            return Err("version vector exceeds maximum device entry limit".to_owned());
        }
        let current = self.0.entry(canonical).or_insert(0);
        if seq > *current {
            *current = seq;
        }
        Ok(())
    }

    /// Pointwise maximum join of two causal histories.
    pub fn join(&self, other: &Self) -> Result<Self, String> {
        let mut merged = self.0.clone();
        for (dev, &seq) in &other.0 {
            let entry = merged.entry(dev.clone()).or_insert(0);
            if seq > *entry {
                *entry = seq;
            }
        }
        Self::from_map(merged)
    }

    /// Partial-order comparison: `Equal`, `Greater`, `Less`, or `Concurrent`.
    pub fn compare(&self, other: &Self) -> CausalOrdering {
        let mut self_greater = false;
        let mut other_greater = false;

        for (k, &v_self) in &self.0 {
            let v_other = other.get(k);
            if v_self > v_other {
                self_greater = true;
            } else if v_other > v_self {
                other_greater = true;
            }
        }
        for (k, &v_other) in &other.0 {
            if !self.0.contains_key(k) && v_other > 0 {
                other_greater = true;
            }
        }

        match (self_greater, other_greater) {
            (false, false) => CausalOrdering::Equal,
            (true, false) => CausalOrdering::Greater,
            (false, true) => CausalOrdering::Less,
            (true, true) => CausalOrdering::Concurrent,
        }
    }
}

/// Strictly synchronized promise attributes. Excludes local reminder/snooze, keyring, and path fields.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PromiseSyncPayload {
    pub id: String,
    pub action_text: String,
    pub counterparty: Option<String>,
    pub owner: PromiseOwner,
    pub raw_input: String,
    pub source_type: SourceType,
    pub source_ref: Option<String>,
    pub due_at_ms: Option<i64>,
    pub due_has_time: bool,
    pub due_timezone: String,
    pub due_confidence: DueConfidence,
    pub status: PromiseStatus,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    pub completed_at_ms: Option<i64>,
    #[serde(default)]
    pub import_fingerprint: Option<String>,
}

impl PromiseSyncPayload {
    pub fn from_promise(promise: &Promise) -> Self {
        Self {
            id: promise.id.clone(),
            action_text: promise.action_text.clone(),
            counterparty: promise.counterparty.clone(),
            owner: promise.owner,
            raw_input: promise.raw_input.clone(),
            source_type: promise.source_type,
            source_ref: sanitize_sync_source_ref(promise.source_ref.as_deref()),
            due_at_ms: promise.due_at_ms,
            due_has_time: promise.due_has_time,
            due_timezone: promise.due_timezone.clone(),
            due_confidence: promise.due_confidence,
            status: promise.status,
            created_at_ms: promise.created_at_ms,
            updated_at_ms: promise.updated_at_ms,
            completed_at_ms: promise.completed_at_ms,
            import_fingerprint: promise.import_fingerprint.clone(),
        }
    }

    /// Reconstructs a full local `Promise` record while preserving device-local snooze state separately.
    pub fn into_local_promise(
        mut self,
        local_snoozed_until_ms: Option<i64>,
    ) -> Result<Promise, String> {
        self.normalize_and_validate()?;
        let effective_snooze = match self.status {
            PromiseStatus::Open => local_snoozed_until_ms,
            PromiseStatus::Done | PromiseStatus::Cancelled => None,
        };
        Ok(Promise {
            id: self.id,
            action_text: self.action_text,
            counterparty: self.counterparty,
            owner: self.owner,
            raw_input: self.raw_input,
            source_type: self.source_type,
            source_ref: self.source_ref,
            due_at_ms: self.due_at_ms,
            due_has_time: self.due_has_time,
            due_timezone: self.due_timezone,
            due_confidence: self.due_confidence,
            status: self.status,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
            completed_at_ms: self.completed_at_ms,
            snoozed_until_ms: effective_snooze,
            import_fingerprint: self.import_fingerprint,
        })
    }

    pub fn normalize_and_validate(&mut self) -> Result<(), String> {
        self.id = parse_uuid_canonical(&self.id, "promise id")?;
        self.action_text =
            normalize_required_text("action_text", &self.action_text, MAX_ACTION_TEXT_LEN)?;
        self.counterparty = normalize_optional_text(
            "counterparty",
            self.counterparty.as_deref(),
            MAX_COUNTERPARTY_LEN,
        )?;
        self.raw_input = normalize_raw_input(&self.raw_input, MAX_RAW_INPUT_LEN)?;
        self.source_ref = sanitize_sync_source_ref(self.source_ref.as_deref());
        self.import_fingerprint = normalize_optional_text(
            "import_fingerprint",
            self.import_fingerprint.as_deref(),
            MAX_FINGERPRINT_LEN,
        )?;
        self.due_at_ms = validate_due_ms(self.due_at_ms)?;
        self.due_timezone = resolve_timezone(Some(&self.due_timezone))?;

        if self.due_at_ms.is_none() {
            if self.due_has_time {
                return Err("due_has_time cannot be true when due_at_ms is null".to_owned());
            }
            if self.due_confidence != DueConfidence::None {
                return Err("due_confidence must be 'none' when due_at_ms is null".to_owned());
            }
        }
        if self.created_at_ms < 0 || self.updated_at_ms < self.created_at_ms {
            return Err("invalid promise lifecycle timestamps".to_owned());
        }
        match self.status {
            PromiseStatus::Done => {
                if self
                    .completed_at_ms
                    .is_none_or(|ts| ts < self.created_at_ms)
                {
                    return Err(
                        "completed_at_ms must be set and >= created_at_ms for done promise"
                            .to_owned(),
                    );
                }
            }
            PromiseStatus::Open | PromiseStatus::Cancelled => {
                if self.completed_at_ms.is_some() {
                    return Err("completed_at_ms must be null unless status is done".to_owned());
                }
            }
        }
        Ok(())
    }

    /// Computes user-visible differing field identifiers against another payload snapshot.
    pub fn differing_fields(&self, other: &Self) -> Vec<String> {
        let mut fields = Vec::new();
        if self.action_text != other.action_text {
            fields.push("actionText".to_owned());
        }
        if self.counterparty != other.counterparty {
            fields.push("counterparty".to_owned());
        }
        if self.owner != other.owner {
            fields.push("owner".to_owned());
        }
        if self.due_at_ms != other.due_at_ms
            || self.due_has_time != other.due_has_time
            || self.due_timezone != other.due_timezone
        {
            fields.push("dueDate".to_owned());
        }
        if self.status != other.status {
            fields.push("status".to_owned());
        }
        fields
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncOpType {
    Upsert,
    Tombstone,
}

impl SyncOpType {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Upsert => "upsert",
            Self::Tombstone => "tombstone",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "upsert" => Ok(Self::Upsert),
            "tombstone" => Ok(Self::Tombstone),
            other => Err(format!("invalid sync op_type '{other}'")),
        }
    }
}

/// Cryptographically signed replication operation stored in `sync_changes` and transmitted in batches.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignedSyncChange {
    pub change_id: String,
    pub entity_id: String,
    pub origin_device_id: String,
    pub origin_seq: u64,
    pub op_type: SyncOpType,
    pub version_vector: VersionVector,
    pub payload: Option<PromiseSyncPayload>,
    pub created_at_ms: i64,
    pub origin_signing_pubkey: Vec<u8>,
    pub signature: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncTrustState {
    Trusted,
    Revoked,
}

impl SyncTrustState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Trusted => "trusted",
            Self::Revoked => "revoked",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "trusted" => Ok(Self::Trusted),
            "revoked" => Ok(Self::Revoked),
            other => Err(format!("invalid trust_state '{other}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncDeviceInfo {
    pub device_id: String,
    pub device_name: String,
    pub fingerprint: String,
    pub trust_state: SyncTrustState,
    pub last_known_addrs: Vec<String>,
    pub paired_at_ms: i64,
    pub last_seen_at_ms: Option<i64>,
    pub last_sync_at_ms: Option<i64>,
    pub last_sync_status: String,
    pub last_sync_error: Option<String>,
    pub revoked_at_ms: Option<i64>,
    pub is_discovered_on_lan: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SyncConflictKind {
    UpdateVsUpdate,
    DeleteVsUpdate,
    UpdateVsDelete,
}

impl SyncConflictKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::UpdateVsUpdate => "update_vs_update",
            Self::DeleteVsUpdate => "delete_vs_update",
            Self::UpdateVsDelete => "update_vs_delete",
        }
    }

    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim() {
            "update_vs_update" => Ok(Self::UpdateVsUpdate),
            "delete_vs_update" => Ok(Self::DeleteVsUpdate),
            "update_vs_delete" => Ok(Self::UpdateVsDelete),
            other => Err(format!("invalid conflict_kind '{other}'")),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictSnapshot {
    pub deleted: bool,
    pub promise: Option<PromiseSyncPayload>,
    pub version_vector: VersionVector,
    pub origin_device_id: String,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncConflictRecord {
    pub id: String,
    pub entity_id: String,
    pub conflict_kind: SyncConflictKind,
    pub local_snapshot: ConflictSnapshot,
    pub remote_snapshot: ConflictSnapshot,
    pub local_device_name: String,
    pub remote_device_name: String,
    pub differing_fields: Vec<String>,
    pub remote_change_id: String,
    pub created_at_ms: i64,
    pub status: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ConflictResolutionChoice {
    KeepLocal,
    UseRemote,
    ManualMerge,
}

fn deserialize_double_option<'de, T, D>(deserializer: D) -> Result<Option<Option<T>>, D::Error>
where
    T: Deserialize<'de>,
    D: serde::Deserializer<'de>,
{
    Ok(Some(Option::<T>::deserialize(deserializer)?))
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ManualMergeInput {
    #[serde(default)]
    pub delete_promise: bool,
    #[serde(default)]
    pub action_text: Option<String>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub counterparty: Option<Option<String>>,
    #[serde(default)]
    pub owner: Option<PromiseOwner>,
    #[serde(default, deserialize_with = "deserialize_double_option")]
    pub due_at_ms: Option<Option<i64>>,
    #[serde(default)]
    pub due_has_time: Option<bool>,
    #[serde(default)]
    pub due_timezone: Option<String>,
    #[serde(default)]
    pub due_confidence: Option<DueConfidence>,
    #[serde(default)]
    pub status: Option<PromiseStatus>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ResolveConflictRequest {
    pub conflict_id: String,
    pub choice: ConflictResolutionChoice,
    #[serde(default)]
    pub merged: Option<ManualMergeInput>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QrMatrix {
    pub width: usize,
    /// Row-major `0` = light, `1` = dark module matrix for safe JSX `<svg>` rendering.
    pub modules: Vec<u8>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingRole {
    Inviter,
    Joiner,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PairingSessionPhase {
    Listening,
    Connecting,
    AwaitingApproval,
    Approved,
    Rejected,
    Expired,
    Cancelled,
    Failed,
}

/// UI-safe pairing session state. Debug output redacts `invitation_text` so bearer secrets are never logged.
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PairingSessionView {
    pub session_id: String,
    pub role: PairingRole,
    pub phase: PairingSessionPhase,
    pub invitation_text: Option<String>,
    pub qr: Option<QrMatrix>,
    pub expires_at_ms: i64,
    pub sas_code: Option<String>,
    pub peer_device_id: Option<String>,
    pub peer_device_name: Option<String>,
    pub peer_fingerprint: Option<String>,
    pub local_approved: bool,
    pub peer_approved: bool,
    pub error_message: Option<String>,
}

impl fmt::Debug for PairingSessionView {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PairingSessionView")
            .field("session_id", &self.session_id)
            .field("role", &self.role)
            .field("phase", &self.phase)
            .field(
                "invitation_text",
                &self.invitation_text.as_ref().map(|_| "[REDACTED]"),
            )
            .field("expires_at_ms", &self.expires_at_ms)
            .field("sas_code", &self.sas_code)
            .field("peer_device_id", &self.peer_device_id)
            .field("peer_device_name", &self.peer_device_name)
            .field("peer_fingerprint", &self.peer_fingerprint)
            .field("local_approved", &self.local_approved)
            .field("peer_approved", &self.peer_approved)
            .field("error_message", &self.error_message)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncPeerRunOutcome {
    pub device_id: String,
    pub device_name: String,
    pub success: bool,
    pub applied_ops: usize,
    pub conflicts_detected: usize,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncRunSummary {
    pub attempted_peers: usize,
    pub succeeded_peers: usize,
    pub total_applied_ops: usize,
    pub total_conflicts_detected: usize,
    pub peer_outcomes: Vec<SyncPeerRunOutcome>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncStatusSnapshot {
    pub identity_ready: bool,
    pub identity_backend: &'static str,
    pub identity_error_code: Option<String>,
    pub identity_error_message: Option<String>,
    pub local_device_id: Option<String>,
    pub local_device_name: Option<String>,
    pub local_fingerprint: Option<String>,
    pub listen_port: Option<u16>,
    pub lan_endpoints: Vec<String>,
    pub mdns_active: bool,
    pub syncing: bool,
    pub last_sync_at_ms: Option<i64>,
    pub last_sync_message: Option<String>,
    pub devices: Vec<SyncDeviceInfo>,
    pub unresolved_conflict_count: usize,
    pub active_pairing: Option<PairingSessionView>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_vector_orders_equal_dominating_and_concurrent_correctly() {
        let d_a = Uuid::new_v4().hyphenated().to_string();
        let d_b = Uuid::new_v4().hyphenated().to_string();
        let d_c = Uuid::new_v4().hyphenated().to_string();

        let mut v1 = VersionVector::new();
        v1.advance_to(&d_a, 1).unwrap();
        let mut v2 = v1.clone();
        assert_eq!(v1.compare(&v2), CausalOrdering::Equal);

        v2.advance_to(&d_a, 2).unwrap();
        assert_eq!(v2.compare(&v1), CausalOrdering::Greater);
        assert_eq!(v1.compare(&v2), CausalOrdering::Less);

        let mut v3 = v1.clone();
        v3.advance_to(&d_b, 1).unwrap();
        assert_eq!(v2.compare(&v3), CausalOrdering::Concurrent);
        assert_eq!(v3.compare(&v2), CausalOrdering::Concurrent);

        let mut joined = v2.join(&v3).unwrap();
        joined.advance_to(&d_c, 1).unwrap();
        assert_eq!(joined.compare(&v2), CausalOrdering::Greater);
        assert_eq!(joined.compare(&v3), CausalOrdering::Greater);
    }

    #[test]
    fn version_vector_join_satisfies_lattice_properties_over_generated_vectors() {
        let ids: Vec<String> = (0..4)
            .map(|_| Uuid::new_v4().hyphenated().to_string())
            .collect();
        let mut seed = 0x5EED_CAFE_u64;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };

        let mut sample_vv = || {
            let mut m = BTreeMap::new();
            for id in &ids {
                let val = next_u64() % 5;
                if val > 0 {
                    m.insert(id.clone(), val);
                }
            }
            VersionVector::from_map(m).unwrap()
        };

        for _ in 0..200 {
            let a = sample_vv();
            let b = sample_vv();
            let c = sample_vv();

            // Reflexive + idempotent join
            assert_eq!(a.compare(&a), CausalOrdering::Equal);
            assert_eq!(a.join(&a).unwrap(), a);

            // Commutative join
            assert_eq!(a.join(&b).unwrap(), b.join(&a).unwrap());

            // Associative join
            assert_eq!(
                a.join(&b).unwrap().join(&c).unwrap(),
                a.join(&b.join(&c).unwrap()).unwrap()
            );

            // Upper bound
            let ab = a.join(&b).unwrap();
            assert!(matches!(
                ab.compare(&a),
                CausalOrdering::Equal | CausalOrdering::Greater
            ));
            assert!(matches!(
                ab.compare(&b),
                CausalOrdering::Equal | CausalOrdering::Greater
            ));

            // Antisymmetry of Less/Greater
            match a.compare(&b) {
                CausalOrdering::Greater => assert_eq!(b.compare(&a), CausalOrdering::Less),
                CausalOrdering::Less => assert_eq!(b.compare(&a), CausalOrdering::Greater),
                CausalOrdering::Equal => assert_eq!(b.compare(&a), CausalOrdering::Equal),
                CausalOrdering::Concurrent => assert_eq!(b.compare(&a), CausalOrdering::Concurrent),
            }
        }
    }

    #[test]
    fn sanitize_sync_source_ref_strips_local_filesystem_paths() {
        assert_eq!(sanitize_sync_source_ref(Some("/home/user/chat.txt")), None);
        assert_eq!(
            sanitize_sync_source_ref(Some("C:\\Users\\Alice\\Desktop\\mail.eml")),
            None
        );
        assert_eq!(sanitize_sync_source_ref(Some("~/Documents/wa.txt")), None);
        assert_eq!(
            sanitize_sync_source_ref(Some("file:///tmp/secret.eml")),
            None
        );
        assert_eq!(
            sanitize_sync_source_ref(Some("WhatsApp line 12")),
            Some("WhatsApp line 12".to_owned())
        );
        assert_eq!(
            sanitize_sync_source_ref(Some("Email · Budget Review")),
            Some("Email · Budget Review".to_owned())
        );
    }

    #[test]
    fn promise_sync_payload_strips_snooze_and_preserves_id_across_conversion() {
        let id = Uuid::now_v7().hyphenated().to_string();
        let promise = Promise {
            id: id.clone(),
            action_text: "Send tax summary".to_owned(),
            counterparty: Some("Meera".to_owned()),
            owner: PromiseOwner::Me,
            raw_input: "I will send tax summary".to_owned(),
            source_type: SourceType::Whatsapp,
            source_ref: Some("/home/roonakyadav/private/chat.txt".to_owned()),
            due_at_ms: Some(1_765_000_000_000),
            due_has_time: true,
            due_timezone: "Asia/Kolkata".to_owned(),
            due_confidence: DueConfidence::Exact,
            status: PromiseStatus::Open,
            created_at_ms: 1_764_900_000_000,
            updated_at_ms: 1_764_900_100_000,
            completed_at_ms: None,
            snoozed_until_ms: Some(1_765_003_600_000),
            import_fingerprint: Some("fp-123".to_owned()),
        };

        let wire = PromiseSyncPayload::from_promise(&promise);
        let json = serde_json::to_string(&wire).unwrap();
        assert!(!json.contains("snoozedUntilMs"));
        assert!(!json.contains("roonakyadav"));
        assert_eq!(wire.source_ref, None);
        assert_eq!(wire.id, id);

        let local = wire.into_local_promise(Some(1_765_999_000_000)).unwrap();
        assert_eq!(local.id, id);
        assert_eq!(local.snoozed_until_ms, Some(1_765_999_000_000));
    }
}
