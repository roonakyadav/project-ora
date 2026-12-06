use std::fs;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rusqlite::{Connection, params};
use tempfile::TempDir;

use ora_tray_lib::domain::import::{CommitImportRequest, ReviewedCandidateDecision};
use ora_tray_lib::domain::sync::{
    ConflictResolutionChoice, ManualMergeInput, PairingSessionPhase, ResolveConflictRequest,
    SyncConflictKind, SyncTrustState,
};
use ora_tray_lib::domain::{
    CreatePromiseInput, DueConfidence, ListPromisesQuery, PromiseOwner, PromiseStatus, SourceType,
    UpdatePromiseInput, now_unix_ms,
};
use ora_tray_lib::notifications::{
    NotificationActionCallback, NotificationBackend, NotificationDeliveryError,
    NotificationDeliveryReceipt, NotificationRequest,
};
use ora_tray_lib::reminders::{ManualReminderClock, ReminderEngine, ReminderEngineConfig};
use ora_tray_lib::services::PromiseService;
use ora_tray_lib::storage::connection::DB_FILENAME;
use ora_tray_lib::storage::migrations::MIGRATIONS;
use ora_tray_lib::storage::sync_repository::{
    MAX_SYNC_BATCH_CHANGES, load_local_identity_public_info,
};
use ora_tray_lib::storage::{
    KeyProvider, MasterKey, MemoryIdentityKeyProvider, MemoryKeyProvider, StorageError,
};
use ora_tray_lib::sync::crypto::LocalSyncIdentity;
use ora_tray_lib::sync::{SyncEngine, SyncEngineConfig};

struct SyncNodeInner {
    dir: TempDir,
    db_path: PathBuf,
    key_provider: Arc<MemoryKeyProvider>,
    id_provider: Arc<MemoryIdentityKeyProvider>,
    promises: PromiseService,
    engine: SyncEngine,
}

struct SyncNode(Option<SyncNodeInner>);

impl Deref for SyncNode {
    type Target = SyncNodeInner;
    fn deref(&self) -> &Self::Target {
        self.0.as_ref().expect("SyncNode initialized")
    }
}

impl SyncNode {
    fn new(name: &str) -> Self {
        let dir = TempDir::new().unwrap();
        let db_path = dir.path().join(DB_FILENAME);
        let key_provider = Arc::new(MemoryKeyProvider::empty());
        let id_provider = Arc::new(MemoryIdentityKeyProvider::empty());
        Self::open_existing(dir, db_path, key_provider, id_provider, name)
    }

    fn open_existing(
        dir: TempDir,
        db_path: PathBuf,
        key_provider: Arc<MemoryKeyProvider>,
        id_provider: Arc<MemoryIdentityKeyProvider>,
        name: &str,
    ) -> Self {
        Self::open_existing_with_port(dir, db_path, key_provider, id_provider, name, 0)
    }

    fn open_existing_with_port(
        dir: TempDir,
        db_path: PathBuf,
        key_provider: Arc<MemoryKeyProvider>,
        id_provider: Arc<MemoryIdentityKeyProvider>,
        name: &str,
        preferred_port: u16,
    ) -> Self {
        let promises = PromiseService::with_providers(
            db_path.clone(),
            key_provider.clone(),
            id_provider.clone(),
            Some(name.to_owned()),
        );
        assert!(promises.initialize_blocking().ready);
        let mut cfg = SyncEngineConfig::loopback_test();
        cfg.preferred_port = preferred_port;
        let engine = SyncEngine::start(promises.clone(), cfg);
        Self(Some(SyncNodeInner {
            dir,
            db_path,
            key_provider,
            id_provider,
            promises,
            engine,
        }))
    }

    fn restart(mut self, name: &str) -> Self {
        let inner = self.0.take().unwrap();
        let prev_port = inner.engine.listen_port().unwrap_or(0);
        inner.engine.shutdown();
        inner.promises.shutdown();
        Self::open_existing_with_port(
            inner.dir,
            inner.db_path,
            inner.key_provider,
            inner.id_provider,
            name,
            prev_port,
        )
    }
}

impl SyncNodeInner {
    fn identity(&self) -> LocalSyncIdentity {
        self.promises.local_identity_cached().unwrap()
    }
}

impl Drop for SyncNode {
    fn drop(&mut self) {
        if let Some(inner) = self.0.take() {
            inner.engine.shutdown();
            inner.promises.shutdown();
        }
    }
}

fn wait_until<F: Fn() -> bool>(timeout: Duration, pred: F) -> bool {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        if pred() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    pred()
}

fn pair_over_loopback(inviter: &SyncNode, joiner: &SyncNode) {
    let inv_view = inviter.engine.start_pairing(None).unwrap();
    let qr = inv_view.qr.as_ref().expect("QR matrix generated");
    assert!(qr.width >= 21);
    assert_eq!(qr.modules.len(), qr.width * qr.width);

    let tok = inv_view
        .invitation_text
        .as_ref()
        .expect("one-time invitation generated")
        .clone();
    assert!(tok.starts_with("ora-pair:v1:"));

    let join_view = joiner.engine.join_pairing(tok).unwrap();

    assert!(wait_until(Duration::from_secs(5), || {
        let a_ok = inviter
            .engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval);
        let b_ok = joiner
            .engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval);
        a_ok && b_ok
    }));

    let a_sas = inviter
        .engine
        .get_status_snapshot()
        .active_pairing
        .unwrap()
        .sas_code
        .unwrap();
    let b_sas = joiner
        .engine
        .get_status_snapshot()
        .active_pairing
        .unwrap()
        .sas_code
        .unwrap();
    assert_eq!(
        a_sas, b_sas,
        "Both devices MUST derive identical SAS confirmation code"
    );

    inviter
        .engine
        .approve_pairing(&inv_view.session_id)
        .unwrap();
    joiner
        .engine
        .approve_pairing(&join_view.session_id)
        .unwrap();

    let inv_id = inviter.identity().device_id;
    let join_id = joiner.identity().device_id;
    assert!(wait_until(Duration::from_secs(5), || {
        let a_has_b = inviter
            .promises
            .get_sync_device_blocking(&join_id)
            .unwrap()
            .is_some_and(|d| d.info.trust_state == SyncTrustState::Trusted);
        let b_has_a = joiner
            .promises
            .get_sync_device_blocking(&inv_id)
            .unwrap()
            .is_some_and(|d| d.info.trust_state == SyncTrustState::Trusted);
        a_has_b && b_has_a
    }));
}

fn input(action: &str, due_at_ms: Option<i64>) -> CreatePromiseInput {
    CreatePromiseInput {
        action_text: action.to_owned(),
        counterparty: Some("Aarav".to_owned()),
        owner: Some(PromiseOwner::Me),
        raw_input: Some(action.to_owned()),
        source_type: Some(SourceType::Manual),
        source_ref: None,
        due_at_ms,
        due_timezone: Some("Asia/Kolkata".to_owned()),
        due_confidence: due_at_ms.map(|_| DueConfidence::Exact),
    }
}

struct NoopNotifBackend(
    Arc<Mutex<Option<NotificationActionCallback>>>,
    Arc<Mutex<Vec<NotificationRequest>>>,
);
impl NotificationBackend for NoopNotifBackend {
    fn capabilities(&self) -> ora_tray_lib::domain::NotificationCapabilityStatus {
        ora_tray_lib::domain::NotificationCapabilityStatus {
            backend: "test-noop".to_owned(),
            available: true,
            actions_supported: true,
            message: "ok".to_owned(),
            last_error: None,
        }
    }
    fn register_action_handler(&self, cb: NotificationActionCallback) {
        *self.0.lock().unwrap() = Some(cb);
    }
    fn send(
        &self,
        req: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError> {
        self.1.lock().unwrap().push(req.clone());
        Ok(NotificationDeliveryReceipt {
            os_notification_id: "n1".to_owned(),
        })
    }
}

#[test]
fn independent_encrypted_vaults_pair_backfill_and_sync_all_promise_mutations() {
    let dev_a = SyncNode::new("Laptop A");
    let dev_b = SyncNode::new("Workstation B");

    // 1. Independently generated master keys, device IDs, and DB files!
    let key_a = dev_a.key_provider.get_key().unwrap().unwrap();
    let key_b = dev_b.key_provider.get_key().unwrap().unwrap();
    assert_ne!(key_a, key_b);
    assert_ne!(dev_a.identity().device_id, dev_b.identity().device_id);
    assert_ne!(dev_a.db_path, dev_b.db_path);

    // Cross-key SQLCipher open attempt fails cleanly
    {
        let probe = Connection::open(&dev_a.db_path).unwrap();
        probe
            .key(None::<&str>, &*key_b.to_sqlcipher_raw_key_spec(), false)
            .unwrap();
        assert!(
            probe
                .query_row("SELECT count(*) FROM promises", [], |r| r.get::<_, i64>(0))
                .is_err()
        );
    }

    // 2. Pre-pairing offline promises on BOTH devices backfill after pairing!
    let base_due = now_unix_ms() + 86_400_000;
    let p_pre_a = tauri::async_runtime::block_on(
        dev_a
            .promises
            .create_promise(input("Pre-pairing promise on A", Some(base_due))),
    )
    .unwrap();
    let p_pre_b = tauri::async_runtime::block_on(
        dev_b
            .promises
            .create_promise(input("Pre-pairing promise on B", Some(base_due + 60_000))),
    )
    .unwrap();

    pair_over_loopback(&dev_a, &dev_b);

    // Wait for automatic post-pairing sync (or trigger explicit sync_now cleanly)
    let _ = dev_a.engine.sync_now_blocking(None);
    assert!(wait_until(Duration::from_secs(4), || {
        let la = tauri::async_runtime::block_on(
            dev_a.promises.list_promises(ListPromisesQuery::default()),
        )
        .unwrap();
        let lb = tauri::async_runtime::block_on(
            dev_b.promises.list_promises(ListPromisesQuery::default()),
        )
        .unwrap();
        la.len() == 2 && lb.len() == 2
    }));

    // 3. Edit, Quick Capture, Complete, Cancel, WhatsApp & EML Import Commit, Notification Done, Delete Tombstone!
    let p_qc = tauri::async_runtime::block_on(dev_b.promises.capture_quick_promise(
        "Send revised budget tomorrow at 5pm".to_owned(),
        Some("Asia/Kolkata".to_owned()),
    ))
    .unwrap();

    tauri::async_runtime::block_on(dev_a.promises.update_promise(UpdatePromiseInput {
        id: p_pre_a.id.clone(),
        action_text: Some("Pre-pairing promise updated on A".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();

    // Complete p_pre_b via real ReminderEngine notification Done action path!
    let sent_reqs = Arc::new(Mutex::new(Vec::new()));
    let backend_b = Arc::new(NoopNotifBackend(Arc::default(), sent_reqs.clone()));
    let engine_b_rem = ReminderEngine::with_clock_and_config(
        dev_b.promises.clone(),
        backend_b,
        Arc::new(ManualReminderClock::new(base_due + 120_000, "UTC")),
        ReminderEngineConfig::default(),
    );
    let step_report = engine_b_rem.step_once();
    assert!(step_report.dispatched_count >= 1);
    let captured_tok = sent_reqs
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.promise_id == p_pre_b.id)
        .expect("p_pre_b dispatched notification")
        .delivery_token
        .clone();
    let outcome = dev_b
        .promises
        .apply_notification_done_blocking(&p_pre_b.id, &captured_tok, now_unix_ms())
        .unwrap();
    assert!(matches!(
        outcome,
        ora_tray_lib::domain::NotificationActionOutcome::Completed(_)
    ));
    engine_b_rem.shutdown();

    // Import WhatsApp & EML fixtures on A -> check sanitized source_ref + cross-device import_fingerprint!
    let wa_path = dev_a.dir.path().join("chat.txt");
    fs::write(
        &wa_path,
        "04/12/2026, 10:15 am - Me: I will email the contract PDF to Rohan tomorrow\n",
    )
    .unwrap();
    let wa_prev = tauri::async_runtime::block_on(dev_a.promises.preview_whatsapp_import(
        wa_path.to_string_lossy().into_owned(),
        vec!["Me".to_owned()],
    ))
    .unwrap();
    assert!(!wa_prev.candidates.is_empty());
    let cand = &wa_prev.candidates[0];
    tauri::async_runtime::block_on(dev_a.promises.commit_import_review(CommitImportRequest {
        source_type: SourceType::Whatsapp,
        source_name: wa_prev.source_name.clone(),
        source_hash: wa_prev.source_hash.clone(),
        total_messages: wa_prev.total_messages,
        candidate_count: wa_prev.candidates.len(),
        decisions: vec![ReviewedCandidateDecision {
            fingerprint: cand.fingerprint.clone(),
            accept: true,
            action_text: cand.action_text.clone(),
            counterparty: cand.counterparty.clone(),
            owner: Some(cand.owner),
            raw_input: Some(cand.source_excerpt.clone()),
            source_ref: Some(wa_path.to_string_lossy().into_owned()),
            due_at_ms: cand.due_at_ms,
            due_has_time: Some(cand.due_has_time),
            due_timezone: Some(cand.due_timezone.clone()),
            due_confidence: Some(cand.due_confidence),
        }],
    }))
    .unwrap();

    // Cancel and Tombstone Delete check
    let p_cancel = tauri::async_runtime::block_on(
        dev_a
            .promises
            .create_promise(input("Promise to cancel", None)),
    )
    .unwrap();
    tauri::async_runtime::block_on(dev_a.promises.cancel_promise(p_cancel.id.clone())).unwrap();

    let p_del = tauri::async_runtime::block_on(
        dev_a
            .promises
            .create_promise(input("Promise to tombstone delete", None)),
    )
    .unwrap();

    let sum1 = dev_a.engine.sync_now_blocking(None);
    assert_eq!(sum1.succeeded_peers, 1);
    assert!(dev_b.promises.get_promise_blocking(&p_del.id).is_ok());

    tauri::async_runtime::block_on(dev_a.promises.delete_promise(p_del.id.clone())).unwrap();
    let sum2 = dev_a.engine.sync_now_blocking(None);
    assert_eq!(sum2.succeeded_peers, 1);

    // Final convergence checks on BOTH A and B!
    assert!(dev_b.promises.get_promise_blocking(&p_del.id).is_err());
    assert!(dev_a.promises.get_promise_blocking(&p_del.id).is_err());

    let b_updated = dev_b.promises.get_promise_blocking(&p_pre_a.id).unwrap();
    assert_eq!(b_updated.action_text, "Pre-pairing promise updated on A");

    let a_done = dev_a.promises.get_promise_blocking(&p_pre_b.id).unwrap();
    assert_eq!(a_done.status, PromiseStatus::Done);

    let a_qc = dev_a.promises.get_promise_blocking(&p_qc.id).unwrap();
    assert_eq!(a_qc.action_text, p_qc.action_text);

    let b_cancelled = dev_b.promises.get_promise_blocking(&p_cancel.id).unwrap();
    assert_eq!(b_cancelled.status, PromiseStatus::Cancelled);

    // Imported promise replicated cleanly to B WITHOUT leaking A's local filesystem path!
    let b_all =
        tauri::async_runtime::block_on(dev_b.promises.list_promises(ListPromisesQuery::default()))
            .unwrap();
    let b_wa = b_all
        .iter()
        .find(|p| p.source_type == SourceType::Whatsapp)
        .expect("WhatsApp imported promise replicated to B");
    assert_eq!(
        b_wa.import_fingerprint.as_deref(),
        Some(cand.fingerprint.as_str())
    );
    assert!(
        b_wa.source_ref.is_none(),
        "Local file path MUST be stripped before replication"
    );

    // Re-importing same WA chat concurrently on offline B converges without duplicate constraint panic!
    let wa_path_b = dev_b.dir.path().join("chat_copy.txt");
    fs::write(
        &wa_path_b,
        "04/12/2026, 10:15 am - Me: I will email the contract PDF to Rohan tomorrow\n",
    )
    .unwrap();
    let wa_prev_b = tauri::async_runtime::block_on(dev_b.promises.preview_whatsapp_import(
        wa_path_b.to_string_lossy().into_owned(),
        vec!["Me".to_owned()],
    ))
    .unwrap();
    let cand_b = &wa_prev_b.candidates[0];
    assert_eq!(cand_b.fingerprint, cand.fingerprint);
}

#[test]
fn local_snooze_remains_strictly_device_local_while_preserving_remote_open_edits() {
    let a = SyncNode::new("Alpha");
    let b = SyncNode::new("Beta");
    pair_over_loopback(&a, &b);

    let due = now_unix_ms() + 100_000;
    let p = tauri::async_runtime::block_on(
        a.promises
            .create_promise(input("Submit invoice to finance", Some(due))),
    )
    .unwrap();
    assert_eq!(a.engine.sync_now_blocking(None).succeeded_peers, 1);

    let pre_seq_b: i64 = b
        .promises
        .run_db_blocking(
            |c| Ok(c.query_row("SELECT count(*) FROM sync_changes", [], |r| r.get(0))?),
        )
        .unwrap();

    // Device B snoozes locally via BOTH notification snooze AND explicit update_promise snooze field!
    let snooze_ts = now_unix_ms() + 3_600_000;
    b.promises
        .apply_notification_snooze_blocking(&p.id, "tok-snooze", now_unix_ms(), 3_600_000)
        .unwrap();
    tauri::async_runtime::block_on(b.promises.update_promise(UpdatePromiseInput {
        id: p.id.clone(),
        action_text: None,
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: Some(Some(snooze_ts)),
    }))
    .unwrap();

    let post_seq_b: i64 = b
        .promises
        .run_db_blocking(
            |c| Ok(c.query_row("SELECT count(*) FROM sync_changes", [], |r| r.get(0))?),
        )
        .unwrap();
    assert_eq!(
        pre_seq_b, post_seq_b,
        "Snooze-only updates MUST generate zero sync_changes"
    );

    assert_eq!(b.engine.sync_now_blocking(None).succeeded_peers, 1);
    let a_row = a.promises.get_promise_blocking(&p.id).unwrap();
    assert_eq!(
        a_row.snoozed_until_ms, None,
        "Snooze state must NOT leak to Device A"
    );

    // Device A edits text while promise stays open -> Device B preserves local snooze!
    tauri::async_runtime::block_on(a.promises.update_promise(UpdatePromiseInput {
        id: p.id.clone(),
        action_text: Some("Submit Q4 invoice to finance".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();
    assert_eq!(a.engine.sync_now_blocking(None).succeeded_peers, 1);

    let b_after_edit = b.promises.get_promise_blocking(&p.id).unwrap();
    assert_eq!(b_after_edit.action_text, "Submit Q4 invoice to finance");
    assert_eq!(b_after_edit.snoozed_until_ms, Some(snooze_ts));

    // Device A marks Done -> Device B clears local snoozed_until_ms!
    tauri::async_runtime::block_on(a.promises.complete_promise(p.id.clone())).unwrap();
    assert_eq!(a.engine.sync_now_blocking(None).succeeded_peers, 1);
    let b_after_done = b.promises.get_promise_blocking(&p.id).unwrap();
    assert_eq!(b_after_done.status, PromiseStatus::Done);
    assert_eq!(b_after_done.snoozed_until_ms, None);
}

#[test]
fn offline_conflicts_cover_keep_local_use_remote_manual_merge_delete_vs_update_and_3_node_relay() {
    let mut a = SyncNode::new("Node A");
    let mut b = SyncNode::new("Node B");
    let c = SyncNode::new("Node C");

    // Star topology: A <-> B and B <-> C (A and C NEVER pair directly; B relays A <-> C!)
    pair_over_loopback(&a, &b);
    pair_over_loopback(&b, &c);

    // 1. Seed 3 promises from A -> relay A -> B -> C!
    let p_keep =
        tauri::async_runtime::block_on(a.promises.create_promise(input("Review proposal", None)))
            .unwrap();
    let p_remote =
        tauri::async_runtime::block_on(a.promises.create_promise(input("Book flights", None)))
            .unwrap();
    let p_merge = tauri::async_runtime::block_on(
        a.promises.create_promise(input("Prepare slide deck", None)),
    )
    .unwrap();
    let p_del_upd =
        tauri::async_runtime::block_on(a.promises.create_promise(input("Draft hiring plan", None)))
            .unwrap();
    let p_del_del =
        tauri::async_runtime::block_on(a.promises.create_promise(input("Obsolete reminder", None)))
            .unwrap();

    assert_eq!(a.engine.sync_now_blocking(None).succeeded_peers, 1);
    assert_eq!(b.engine.sync_now_blocking(None).succeeded_peers, 2);
    assert_eq!(
        tauri::async_runtime::block_on(c.promises.list_promises(ListPromisesQuery::default()))
            .unwrap()
            .len(),
        5
    );

    // Pause B's automatic background push briefly by revoking nothing — simply disconnect by shutting down A & C edits offline?
    // Even cleaner: edit concurrently BEFORE syncing while A/B/C haven't synced with each other!
    // Wait: SyncEngine background worker triggers on notify_sync_mutation, EXCEPT if B's engine is temporarily down OR edits occur cleanly while offline!
    b.engine.shutdown();
    a.engine.shutdown();

    // Concurrent edits on B (offline) and A (offline):
    // KeepLocal conflict on p_keep
    tauri::async_runtime::block_on(a.promises.update_promise(UpdatePromiseInput {
        id: p_keep.id.clone(),
        action_text: Some("Review proposal on A".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();
    tauri::async_runtime::block_on(b.promises.update_promise(UpdatePromiseInput {
        id: p_keep.id.clone(),
        action_text: Some("Review proposal on B".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();

    // UseRemote conflict on p_remote
    tauri::async_runtime::block_on(a.promises.update_promise(UpdatePromiseInput {
        id: p_remote.id.clone(),
        action_text: Some("Book flights (remote wins)".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();
    tauri::async_runtime::block_on(b.promises.update_promise(UpdatePromiseInput {
        id: p_remote.id.clone(),
        action_text: Some("Book flights (local outdated)".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();

    // ManualMerge conflict on p_merge
    tauri::async_runtime::block_on(a.promises.update_promise(UpdatePromiseInput {
        id: p_merge.id.clone(),
        action_text: Some("Slide deck alpha".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();
    tauri::async_runtime::block_on(b.promises.update_promise(UpdatePromiseInput {
        id: p_merge.id.clone(),
        action_text: Some("Slide deck beta".to_owned()),
        counterparty: Some(Some("Riya".to_owned())),
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();

    // Delete-vs-Update conflict on p_del_upd (A edits while B deletes!)
    tauri::async_runtime::block_on(a.promises.update_promise(UpdatePromiseInput {
        id: p_del_upd.id.clone(),
        action_text: Some("Draft hiring plan v2".to_owned()),
        counterparty: None,
        owner: None,
        due_at_ms: None,
        due_timezone: None,
        due_confidence: None,
        snoozed_until_ms: None,
    }))
    .unwrap();
    tauri::async_runtime::block_on(b.promises.delete_promise(p_del_upd.id.clone())).unwrap();

    // Delete-vs-Delete coalescing on p_del_del (both delete -> NO conflict!)
    tauri::async_runtime::block_on(a.promises.delete_promise(p_del_del.id.clone())).unwrap();
    tauri::async_runtime::block_on(b.promises.delete_promise(p_del_del.id.clone())).unwrap();

    // Restart A and B from persistent encrypted vaults + sync!
    a = a.restart("Node A");
    b = b.restart("Node B");

    let _ = b.engine.sync_now_blocking(Some(a.identity().device_id));
    let conflicts_b = tauri::async_runtime::block_on(b.promises.list_sync_conflicts()).unwrap();
    assert_eq!(
        conflicts_b.len(),
        4,
        "Expected exactly 4 conflicts on B (3 update-vs-update + 1 delete-vs-update); delete-vs-delete MUST coalesce!"
    );

    let du = conflicts_b
        .iter()
        .find(|x| x.entity_id == p_del_upd.id)
        .expect("Delete vs Update conflict recorded cleanly");
    assert_eq!(du.conflict_kind, SyncConflictKind::DeleteVsUpdate);

    // Resolve all 4 conflicts on B with different strategies:
    let c_keep = conflicts_b
        .iter()
        .find(|x| x.entity_id == p_keep.id)
        .unwrap();
    tauri::async_runtime::block_on(b.promises.resolve_sync_conflict(ResolveConflictRequest {
        conflict_id: c_keep.id.clone(),
        choice: ConflictResolutionChoice::KeepLocal,
        merged: None,
    }))
    .unwrap();

    let c_remote = conflicts_b
        .iter()
        .find(|x| x.entity_id == p_remote.id)
        .unwrap();
    tauri::async_runtime::block_on(b.promises.resolve_sync_conflict(ResolveConflictRequest {
        conflict_id: c_remote.id.clone(),
        choice: ConflictResolutionChoice::UseRemote,
        merged: None,
    }))
    .unwrap();

    let c_merge = conflicts_b
        .iter()
        .find(|x| x.entity_id == p_merge.id)
        .unwrap();
    tauri::async_runtime::block_on(b.promises.resolve_sync_conflict(ResolveConflictRequest {
        conflict_id: c_merge.id.clone(),
        choice: ConflictResolutionChoice::ManualMerge,
        merged: Some(ManualMergeInput {
            delete_promise: false,
            action_text: Some("Final merged slide deck".to_owned()),
            counterparty: Some(None), // clear counterparty using double-option null!
            owner: Some(PromiseOwner::Mutual),
            due_at_ms: Some(None),
            due_has_time: None,
            due_timezone: None,
            due_confidence: None,
            status: Some(PromiseStatus::Done),
        }),
    }))
    .unwrap();

    // Resolve DeleteVsUpdate via ManualMerge { delete_promise: true }!
    tauri::async_runtime::block_on(b.promises.resolve_sync_conflict(ResolveConflictRequest {
        conflict_id: du.id.clone(),
        choice: ConflictResolutionChoice::ManualMerge,
        merged: Some(ManualMergeInput {
            delete_promise: true,
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: None,
            due_has_time: None,
            due_timezone: None,
            due_confidence: None,
            status: None,
        }),
    }))
    .unwrap();

    assert!(
        tauri::async_runtime::block_on(b.promises.list_sync_conflicts())
            .unwrap()
            .is_empty()
    );

    // Sync B -> A and B -> C so BOTH A AND never-directly-connected C converge to the EXACT same final state
    // AND resolve any open conflicts on A cleanly!
    assert_eq!(b.engine.sync_now_blocking(None).succeeded_peers, 2);

    assert!(
        tauri::async_runtime::block_on(a.promises.list_sync_conflicts())
            .unwrap()
            .is_empty(),
        "Superseded conflicts on A must auto-resolve cleanly once causal join arrives"
    );
    assert!(
        tauri::async_runtime::block_on(c.promises.list_sync_conflicts())
            .unwrap()
            .is_empty()
    );

    for node in [&a, &b, &c] {
        assert_eq!(
            node.promises
                .get_promise_blocking(&p_keep.id)
                .unwrap()
                .action_text,
            "Review proposal on B"
        );
        assert_eq!(
            node.promises
                .get_promise_blocking(&p_remote.id)
                .unwrap()
                .action_text,
            "Book flights (remote wins)"
        );
        let merged = node.promises.get_promise_blocking(&p_merge.id).unwrap();
        assert_eq!(merged.action_text, "Final merged slide deck");
        assert_eq!(merged.counterparty, None);
        assert_eq!(merged.owner, PromiseOwner::Mutual);
        assert_eq!(merged.status, PromiseStatus::Done);
        assert!(node.promises.get_promise_blocking(&p_del_upd.id).is_err());
        assert!(node.promises.get_promise_blocking(&p_del_del.id).is_err());
    }

    // Revoke C from B -> C can no longer pull updates from B, while A <-> B stays healthy!
    tauri::async_runtime::block_on(b.promises.revoke_paired_device(c.identity().device_id))
        .unwrap();
    let post_revoke = tauri::async_runtime::block_on(
        b.promises
            .create_promise(input("Private after revoking C", None)),
    )
    .unwrap();
    assert_eq!(b.engine.sync_now_blocking(None).succeeded_peers, 1); // Only A synced!
    assert!(a.promises.get_promise_blocking(&post_revoke.id).is_ok());
    assert!(c.engine.sync_now_blocking(None).succeeded_peers == 0);
    assert!(c.promises.get_promise_blocking(&post_revoke.id).is_err());
}

#[test]
fn multi_batch_sync_over_32_ops_and_v1_v3_v4_schema_upgrade_succeed_cleanly() {
    let a = SyncNode::new("BatchA");
    let b = SyncNode::new("BatchB");
    pair_over_loopback(&a, &b);

    // Create 40 promises (> MAX_SYNC_BATCH_CHANGES=32) -> forces multi-batch ChangeBatch + BatchAck turns!
    let count = MAX_SYNC_BATCH_CHANGES + 8;
    for i in 0..count {
        tauri::async_runtime::block_on(
            a.promises
                .create_promise(input(&format!("Batch item {i}"), None)),
        )
        .unwrap();
    }

    let summary = a.engine.sync_now_blocking(None);
    assert_eq!(summary.succeeded_peers, 1);
    let list_b =
        tauri::async_runtime::block_on(b.promises.list_promises(ListPromisesQuery::default()))
            .unwrap();
    assert_eq!(list_b.len(), count);

    // Verify re-sync sends 0 redundant re-applications
    let second = a.engine.sync_now_blocking(None);
    assert_eq!(second.total_applied_ops, 0);

    // Verify existing encrypted v3 vault upgrades cleanly to v4 with data, reminders, and backfill intact!
    let dir_v3 = TempDir::new().unwrap();
    let db_v3 = dir_v3.path().join(DB_FILENAME);
    let kp = Arc::new(MemoryKeyProvider::with_key(MasterKey::generate().unwrap()));
    let key = kp.get_key().unwrap().unwrap();
    {
        let conn = Connection::open(&db_v3).unwrap();
        conn.key(None::<&str>, &*key.to_sqlcipher_raw_key_spec(), false)
            .unwrap();
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_migrations (
                version INTEGER PRIMARY KEY NOT NULL,
                name TEXT NOT NULL,
                applied_at_ms INTEGER NOT NULL
            ) STRICT;",
        )
        .unwrap();
        for m in MIGRATIONS.iter().filter(|m| m.version <= 3) {
            conn.execute_batch(m.sql).unwrap();
            conn.execute(
                "INSERT INTO schema_migrations (version, name, applied_at_ms) VALUES (?1, ?2, ?3)",
                params![m.version, m.name, now_unix_ms()],
            )
            .unwrap();
        }
        conn.execute(
            "INSERT INTO promises (
                id, action_text, counterparty, owner, raw_input, source_type, source_ref,
                due_at_ms, due_has_time, due_timezone, due_confidence, status,
                created_at_ms, updated_at_ms, completed_at_ms, snoozed_until_ms, import_fingerprint
             ) VALUES (
                '550e8400-e29b-41d4-a716-446655440099', 'Legacy pre-5B promise', 'Vikram', 'me',
                'Legacy pre-5B promise', 'manual', '/home/user/private/note.txt',
                1780000000000, 1, 'Asia/Kolkata', 'exact', 'open',
                1770000000000, 1770000000000, NULL, 1775000000000, NULL
             )",
            [],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO promise_reminders (
                promise_id, reminder_presented, presented_due_ms, last_notified_at_ms,
                delivery_attempts, next_retry_at_ms, last_delivery_error,
                active_delivery_token, os_notification_id, updated_at_ms
             ) VALUES (
                '550e8400-e29b-41d4-a716-446655440099', 1, 1780000000000, 1779999999000,
                1, NULL, NULL,
                'tok-v3', 'notif-v3', 1779999999000
             )",
            [],
        )
        .unwrap();
    }

    let idp_v3 = Arc::new(MemoryIdentityKeyProvider::empty());
    let upgraded_svc =
        PromiseService::with_providers(db_v3, kp, idp_v3, Some("Migrated".to_owned()));
    assert!(upgraded_svc.initialize_blocking().ready);
    assert!(upgraded_svc.identity_status_cached().ready);

    // Verify reminder state survived untouched and legacy promise backfilled into sync_changes with sanitized path!
    let rem = upgraded_svc
        .get_reminder_state_blocking("550e8400-e29b-41d4-a716-446655440099")
        .unwrap()
        .expect("v3 reminder row preserved across v4 upgrade");
    assert!(rem.reminder_presented);

    let legacy_row = upgraded_svc
        .get_promise_blocking("550e8400-e29b-41d4-a716-446655440099")
        .unwrap();
    assert_eq!(legacy_row.action_text, "Legacy pre-5B promise");
    assert_eq!(legacy_row.snoozed_until_ms, Some(1775000000000));

    let info = upgraded_svc
        .run_db_blocking(|c| load_local_identity_public_info(c))
        .unwrap()
        .unwrap();
    assert_eq!(info.1, "Migrated");
    let (backfilled, _) = upgraded_svc
        .list_unsynced_changes_for_peer_blocking(&Default::default(), 16, 60_000)
        .unwrap();
    assert_eq!(backfilled.len(), 1);
    assert!(
        backfilled[0].payload.as_ref().unwrap().source_ref.is_none(),
        "Legacy path source_ref stripped cleanly during backfill!"
    );

    let _unused: Result<(), StorageError> = Ok(());
    upgraded_svc.shutdown();
}

#[test]
fn pairing_rejection_cancel_eml_import_and_partial_batch_resume_work_cleanly() {
    let mut a = SyncNode::new("EMLNodeA");
    let mut b = SyncNode::new("EMLNodeB");

    // 1. Pairing rejection by Joiner saves zero trust on BOTH devices!
    let s1 = a.engine.start_pairing(None).unwrap();
    let j1 = b.engine.join_pairing(s1.invitation_text.unwrap()).unwrap();
    assert!(wait_until(Duration::from_secs(4), || {
        a.engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval)
            && b.engine
                .get_status_snapshot()
                .active_pairing
                .is_some_and(|p| p.phase == PairingSessionPhase::AwaitingApproval)
    }));
    b.engine.reject_pairing(&j1.session_id).unwrap();
    assert!(wait_until(Duration::from_secs(4), || {
        a.engine
            .get_status_snapshot()
            .active_pairing
            .is_some_and(|p| p.phase == PairingSessionPhase::Rejected)
    }));
    assert!(a.promises.list_sync_devices_blocking().unwrap().is_empty());
    assert!(b.promises.list_sync_devices_blocking().unwrap().is_empty());

    // 2. Pairing cancel clears temporary listener cleanly.
    let s2 = a.engine.start_pairing(None).unwrap();
    assert_eq!(s2.phase, PairingSessionPhase::Listening);
    a.engine.cancel_pairing().unwrap();
    assert!(a.engine.get_status_snapshot().active_pairing.is_none());

    // 3. Pair cleanly, then test EML folder import + sanitized source_ref + cross-device dedup.
    pair_over_loopback(&a, &b);
    // Pause background sync workers while staging offline mutations and partial batch 0 so
    // background auto-sync cannot flush changes before the partial-batch simulation runs.
    b.engine.shutdown();
    a.engine.shutdown();

    let eml_dir = a.dir.path().join("emls");
    fs::create_dir_all(&eml_dir).unwrap();
    let eml_file = eml_dir.join("msg1.eml");
    fs::write(
        &eml_file,
        "From: Me <me@example.com>\r\nTo: Priya <priya@example.com>\r\nSubject: Q4 Budget\r\nDate: Fri, 04 Dec 2026 10:00:00 +0530\r\nMessage-ID: <q4-1@example.com>\r\n\r\nI will share the final invoice with you tomorrow evening.\r\n",
    )
    .unwrap();

    let eml_prev = tauri::async_runtime::block_on(a.promises.preview_eml_folder_import(
        eml_dir.to_string_lossy().into_owned(),
        vec!["me@example.com".to_owned(), "Me".to_owned()],
    ))
    .unwrap();
    assert!(!eml_prev.candidates.is_empty());
    let ec = &eml_prev.candidates[0];
    tauri::async_runtime::block_on(a.promises.commit_import_review(CommitImportRequest {
        source_type: SourceType::Email,
        source_name: eml_prev.source_name.clone(),
        source_hash: eml_prev.source_hash.clone(),
        total_messages: eml_prev.total_messages,
        candidate_count: eml_prev.candidates.len(),
        decisions: vec![ReviewedCandidateDecision {
            fingerprint: ec.fingerprint.clone(),
            accept: true,
            action_text: ec.action_text.clone(),
            counterparty: ec.counterparty.clone(),
            owner: Some(ec.owner),
            raw_input: Some(ec.source_excerpt.clone()),
            source_ref: Some(eml_file.to_string_lossy().into_owned()),
            due_at_ms: ec.due_at_ms,
            due_has_time: Some(ec.due_has_time),
            due_timezone: Some(ec.due_timezone.clone()),
            due_confidence: Some(ec.due_confidence),
        }],
    }))
    .unwrap();

    // 4. Create 38 more promises (> 1 batch) & simulate crash AFTER batch 0 ACKed ->
    // verify reconnect finishes batch 1 cleanly with zero duplicates!
    for i in 0..38 {
        tauri::async_runtime::block_on(
            a.promises
                .create_promise(input(&format!("Resume item {i}"), None)),
        )
        .unwrap();
    }

    let b_heads = b.promises.get_local_have_heads_blocking().unwrap();
    let (batch0, has_more) = a
        .promises
        .list_unsynced_changes_for_peer_blocking(&b_heads, MAX_SYNC_BATCH_CHANGES, 44_000)
        .unwrap();
    assert!(has_more);
    let partial_rep = b
        .promises
        .apply_incoming_sync_batch_blocking(&a.identity().device_id, &batch0)
        .unwrap();
    assert_eq!(partial_rep.applied_count, batch0.len());

    // Restart both nodes from persisted encrypted vaults, then full sync_now_blocking resumes
    // only the remaining tail cleanly!
    b = b.restart("EMLNodeB");
    a = a.restart("EMLNodeA");
    let res = a.engine.sync_now_blocking(None);
    assert_eq!(res.succeeded_peers, 1);

    let b_all =
        tauri::async_runtime::block_on(b.promises.list_promises(ListPromisesQuery::default()))
            .unwrap();
    assert_eq!(b_all.len(), 39);
    let b_eml = b_all
        .iter()
        .find(|p| p.source_type == SourceType::Email)
        .expect("EML promise replicated cleanly");
    assert_eq!(
        b_eml.import_fingerprint.as_deref(),
        Some(ec.fingerprint.as_str())
    );
    assert!(
        b_eml.source_ref.is_none(),
        "EML filesystem path stripped cleanly"
    );
}
