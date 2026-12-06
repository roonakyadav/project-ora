use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use tempfile::TempDir;

use ora_tray_lib::domain::import::{CommitImportRequest, ReviewedCandidateDecision};
use ora_tray_lib::domain::{
    CreatePromiseInput, DEFAULT_SNOOZE_DURATION_MS, DueConfidence, NotificationActionKind,
    NotificationActionOutcome, NotificationCapabilityStatus, PromiseOwner, PromiseStatus,
    SourceType, UpdatePromiseInput,
};
use ora_tray_lib::notifications::{
    ActionCallbackSlot, NotificationActionCallback, NotificationActionEvent, NotificationBackend,
    NotificationDeliveryError, NotificationDeliveryReceipt, NotificationRequest,
    build_notification_content, decode_action_payload, encode_action_payload,
};
use ora_tray_lib::reminders::{
    ActionHandleResult, ManualReminderClock, ReminderEngine, ReminderEngineConfig,
    compute_effective_reminder_trigger_ms,
};
use ora_tray_lib::services::PromiseService;
use ora_tray_lib::storage::connection::DB_FILENAME;
use ora_tray_lib::storage::{MemoryIdentityKeyProvider, MemoryKeyProvider};

/// Thread-safe mock OS notification adapter supporting scripted failures, capability toggling,
/// dismissed notification tracking, and direct simulation of OS action invocations.
#[derive(Default)]
struct MockNotificationState {
    sent: Vec<NotificationRequest>,
    dismissed: Vec<String>,
    scripted_results: VecDeque<Result<NotificationDeliveryReceipt, NotificationDeliveryError>>,
    capabilities: Option<NotificationCapabilityStatus>,
    next_os_id: u64,
}

#[derive(Clone, Default)]
struct MockNotificationBackend {
    callbacks: Arc<ActionCallbackSlot>,
    state: Arc<Mutex<MockNotificationState>>,
}

impl MockNotificationBackend {
    fn new() -> Self {
        Self::default()
    }

    fn set_capabilities(&self, status: NotificationCapabilityStatus) {
        self.state.lock().unwrap().capabilities = Some(status);
    }

    fn push_next_result(
        &self,
        res: Result<NotificationDeliveryReceipt, NotificationDeliveryError>,
    ) {
        self.state.lock().unwrap().scripted_results.push_back(res);
    }

    fn sent_requests(&self) -> Vec<NotificationRequest> {
        self.state.lock().unwrap().sent.clone()
    }

    fn clear_sent(&self) {
        self.state.lock().unwrap().sent.clear();
    }

    fn dismissed_ids(&self) -> Vec<String> {
        self.state.lock().unwrap().dismissed.clone()
    }

    fn trigger_action(
        &self,
        promise_id: &str,
        delivery_token: &str,
        action: NotificationActionKind,
        os_notification_id: Option<&str>,
    ) {
        self.callbacks.emit(NotificationActionEvent {
            promise_id: promise_id.to_owned(),
            delivery_token: delivery_token.to_owned(),
            action,
            os_notification_id: os_notification_id.map(str::to_owned),
        });
    }
}

impl NotificationBackend for MockNotificationBackend {
    fn capabilities(&self) -> NotificationCapabilityStatus {
        self.state
            .lock()
            .unwrap()
            .capabilities
            .clone()
            .unwrap_or_else(|| NotificationCapabilityStatus {
                backend: "MockNotificationBackend".to_owned(),
                available: true,
                actions_supported: true,
                message: "Mock native backend healthy with actions".to_owned(),
                last_error: None,
            })
    }

    fn send(
        &self,
        request: &NotificationRequest,
    ) -> Result<NotificationDeliveryReceipt, NotificationDeliveryError> {
        let mut guard = self.state.lock().unwrap();
        if let Some(ref caps) = guard.capabilities {
            if !caps.available {
                return Err(NotificationDeliveryError::ServerUnavailable(
                    "mock_server_unavailable".to_owned(),
                ));
            }
            if !caps.actions_supported {
                return Err(NotificationDeliveryError::ActionsUnsupported(
                    "mock_actions_unsupported".to_owned(),
                ));
            }
        }

        if let Some(scripted) = guard.scripted_results.pop_front() {
            if scripted.is_ok() {
                guard.sent.push(request.clone());
            }
            return scripted;
        }

        guard.next_os_id += 1;
        let os_id = format!("mock-notif-{}", guard.next_os_id);
        guard.sent.push(request.clone());
        Ok(NotificationDeliveryReceipt {
            os_notification_id: os_id,
        })
    }

    fn dismiss(&self, os_notification_id: &str) {
        self.state
            .lock()
            .unwrap()
            .dismissed
            .push(os_notification_id.to_owned());
    }

    fn register_action_handler(&self, handler: NotificationActionCallback) {
        self.callbacks.set(handler);
    }
}

fn setup_isolated_vault() -> (
    TempDir,
    std::path::PathBuf,
    Arc<MemoryKeyProvider>,
    PromiseService,
) {
    let dir = TempDir::new().expect("create temp dir");
    let db_path = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let service = PromiseService::with_provider(db_path.clone(), provider.clone());
    assert!(service.initialize_blocking().ready);
    (dir, db_path, provider, service)
}

fn make_input(action: &str, due_at_ms: Option<i64>, due_tz: &str) -> CreatePromiseInput {
    CreatePromiseInput {
        action_text: action.to_owned(),
        counterparty: Some("Yash".to_owned()),
        owner: Some(PromiseOwner::Me),
        raw_input: Some(format!(
            "{action} (imported raw secret notes /tmp/private/msg.eml)"
        )),
        source_type: Some(SourceType::Manual),
        source_ref: Some("/home/alice/private/mail.eml".to_owned()),
        due_at_ms,
        due_timezone: Some(due_tz.to_owned()),
        due_confidence: Some(if due_at_ms.is_some() {
            DueConfidence::Exact
        } else {
            DueConfidence::None
        }),
    }
}

fn utc_ms(iso: &str) -> i64 {
    iso.parse::<jiff::Timestamp>()
        .expect("valid RFC3339 timestamp")
        .as_millisecond()
}

#[test]
fn scheduler_selects_next_due_applies_date_only_0900_and_never_mutates_stored_deadline() {
    let (_dir, _db, _kp, service) = setup_isolated_vault();
    let backend = Arc::new(MockNotificationBackend::new());

    // 2026-06-15 08:30:00Z (30 minutes before 09:00 UTC)
    let base_now = utc_ms("2026-06-15T08:30:00Z");
    let clock = Arc::new(ManualReminderClock::new(base_now, "UTC"));
    let engine = ReminderEngine::with_clock_and_config(
        service.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );

    // 1. Timed promise due in 5 minutes (08:35Z)
    let timed_due_ms = utc_ms("2026-06-15T08:35:00Z");
    let p_timed = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Timed deliverable",
        Some(timed_due_ms),
        "UTC",
    )))
    .unwrap();

    // 2. Date-only promise for 2026-06-15 stored at 00:00Z -> reminder must wait until 09:00Z!
    let date_only_stored_ms = utc_ms("2026-06-15T00:00:00Z");
    let p_date_only_raw = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Date-only contract",
        Some(date_only_stored_ms),
        "UTC",
    )))
    .unwrap();
    let p_date_only = tauri::async_runtime::block_on(service.update_promise_with_due_flag(
        UpdatePromiseInput {
            id: p_date_only_raw.id.clone(),
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: None,
            due_timezone: None,
            due_confidence: None,
            snoozed_until_ms: None,
        },
        Some(false),
    ))
    .unwrap();
    assert!(!p_date_only.due_has_time);

    // 3. Open promise without due date -> never scheduled
    let p_no_due = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Backlog thought",
        None,
        "UTC",
    )))
    .unwrap();
    assert!(compute_effective_reminder_trigger_ms(&p_no_due, "UTC").is_none());

    // 4. Done & Cancelled promises even if due -> excluded
    let p_done = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Already finished",
        Some(base_now - 60_000),
        "UTC",
    )))
    .unwrap();
    tauri::async_runtime::block_on(service.complete_promise(p_done.id.clone())).unwrap();

    let p_cancelled = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Dropped task",
        Some(base_now - 60_000),
        "UTC",
    )))
    .unwrap();
    tauri::async_runtime::block_on(service.cancel_promise(p_cancelled.id.clone())).unwrap();

    // At 08:30Z nothing is due yet; next wakeup must be timed_due_ms (08:35Z).
    let r0 = engine.step_once();
    assert!(!r0.skipped_locked);
    assert_eq!(r0.dispatched_count, 0);
    assert_eq!(r0.next_wakeup_ms, Some(timed_due_ms));

    // At 08:35Z timed promise fires; next wakeup shifts to 09:00Z for date-only promise.
    clock.set_now_ms(timed_due_ms);
    let r1 = engine.step_once();
    assert_eq!(r1.dispatched_count, 1);
    assert_eq!(r1.next_wakeup_ms, Some(utc_ms("2026-06-15T09:00:00Z")));
    let sent1 = backend.sent_requests();
    assert_eq!(sent1.len(), 1);
    assert_eq!(sent1[0].promise_id, p_timed.id);

    // At 08:59:59Z date-only is still waiting for 09:00 local time.
    clock.set_now_ms(utc_ms("2026-06-15T08:59:59Z"));
    let r2 = engine.step_once();
    assert_eq!(r2.dispatched_count, 0);
    assert_eq!(backend.sent_requests().len(), 1);

    // At 09:00:00Z date-only fires, AND its stored due_at_ms / due_has_time in SQLite remain untouched!
    clock.set_now_ms(utc_ms("2026-06-15T09:00:00Z"));
    let r3 = engine.step_once();
    assert_eq!(r3.dispatched_count, 1);
    assert_eq!(r3.next_wakeup_ms, None);
    let sent2 = backend.sent_requests();
    assert_eq!(sent2.len(), 2);
    assert_eq!(sent2[1].promise_id, p_date_only.id);

    let persisted = service.get_promise_blocking(&p_date_only.id).unwrap();
    assert_eq!(persisted.due_at_ms, Some(date_only_stored_ms));
    assert!(!persisted.due_has_time);

    engine.shutdown();
}

#[test]
fn scheduler_respects_timezone_changes_midnight_and_dst_transitions() {
    let (_dir, _db, _kp, service) = setup_isolated_vault();
    let backend = Arc::new(MockNotificationBackend::new());

    // Midnight-adjacent date stored in UTC for 2026-03-08 (US Eastern spring-forward day, UTC-4).
    let stored_utc = utc_ms("2026-03-08T00:00:00Z");
    let raw = tauri::async_runtime::block_on(service.create_promise(make_input(
        "DST spring-forward check",
        Some(stored_utc),
        "America/New_York",
    )))
    .unwrap();
    let p_dst = tauri::async_runtime::block_on(service.update_promise_with_due_flag(
        UpdatePromiseInput {
            id: raw.id.clone(),
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: None,
            due_timezone: None,
            due_confidence: None,
            snoozed_until_ms: None,
        },
        Some(false),
    ))
    .unwrap();

    // 2026-03-08 in America/New_York resolves 2026-03-07 19:00 EST! Wait: 00:00Z on Mar 8 is
    // 19:00 on Mar 7 in America/New_York! Let's check exact resolved date-only policy:
    // If due_timezone is Asia/Kolkata and stored_utc = 2026-03-08T18:30:00Z -> local date is Mar 9!
    // Meanwhile if due_at_ms is noon UTC (2026-03-08T12:00:00Z), date in America/New_York is Mar 8.
    // On Mar 8, 2026 (EDT = UTC-4 after 02:00 spring forward), 09:00 EDT == 13:00:00Z!
    let dst_noon_utc = utc_ms("2026-03-08T12:00:00Z");
    let updated_dst = tauri::async_runtime::block_on(service.update_promise_with_due_flag(
        UpdatePromiseInput {
            id: p_dst.id.clone(),
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: Some(Some(dst_noon_utc)),
            due_timezone: Some("America/New_York".to_owned()),
            due_confidence: None,
            snoozed_until_ms: None,
        },
        Some(false),
    ))
    .unwrap();

    // Before spring-forward trigger: 08:59 EDT == 12:59Z
    let clock = Arc::new(ManualReminderClock::new(
        utc_ms("2026-03-08T12:59:00Z"),
        "America/New_York",
    ));
    let engine = ReminderEngine::with_clock_and_config(
        service.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );

    // 09:00 EDT on Mar 8 == 13:00Z (NOT 14:00Z!)
    let spring_0900 = utc_ms("2026-03-08T13:00:00Z");
    assert_eq!(
        compute_effective_reminder_trigger_ms(&updated_dst, "America/New_York"),
        Some(spring_0900)
    );
    let r0 = engine.step_once();
    assert_eq!(r0.dispatched_count, 0);
    assert_eq!(r0.next_wakeup_ms, Some(spring_0900));

    // Live host timezone change while travelling to Asia/Kolkata (+05:30):
    // For calendar date 2026-03-08, 09:00 IST == 03:30Z, which is ALREADY in the past at 12:59Z!
    clock.set_timezone("Asia/Kolkata");
    let r_tz = engine.step_once();
    assert_eq!(
        r_tz.dispatched_count, 1,
        "switching local timezone earlier shifts 09:00 local trigger and dispatches immediately"
    );

    // Fall-back DST check in America/New_York (2026-11-01: EST = UTC-5 after 02:00 fall-back -> 09:00 EST == 14:00Z)
    let fallback_raw = tauri::async_runtime::block_on(service.create_promise(make_input(
        "DST fall-back check",
        Some(utc_ms("2026-11-01T12:00:00Z")),
        "America/New_York",
    )))
    .unwrap();
    let fallback_promise = tauri::async_runtime::block_on(service.update_promise_with_due_flag(
        UpdatePromiseInput {
            id: fallback_raw.id,
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: None,
            due_timezone: None,
            due_confidence: None,
            snoozed_until_ms: None,
        },
        Some(false),
    ))
    .unwrap();
    assert_eq!(
        compute_effective_reminder_trigger_ms(&fallback_promise, "America/New_York"),
        Some(utc_ms("2026-11-01T14:00:00Z"))
    );

    engine.shutdown();
}

#[test]
fn scheduler_batches_overdue_backlog_staggers_bursts_and_retries_transient_failures() {
    let (_dir, _db, _kp, service) = setup_isolated_vault();
    let backend = Arc::new(MockNotificationBackend::new());

    let t0 = utc_ms("2026-07-01T10:00:00Z");
    let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
    let engine = ReminderEngine::with_clock_and_config(
        service.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );

    // Create 5 overdue promises (max_batch_size = 3, overdue_stagger_ms = 30_000).
    let mut ids = Vec::new();
    for i in 0..5 {
        let p = tauri::async_runtime::block_on(service.create_promise(make_input(
            &format!("Overdue item {i}"),
            Some(t0 - 10_000 + (i as i64) * 1_000),
            "UTC",
        )))
        .unwrap();
        ids.push(p.id);
    }

    // First burst must dispatch at most 3 and signal stagger until t0 + 30s.
    let b1 = engine.step_once();
    assert_eq!(b1.dispatched_count, 3);
    assert!(b1.has_remaining_backlog);
    assert_eq!(b1.next_wakeup_ms, Some(t0 + 30_000));
    assert_eq!(backend.sent_requests().len(), 3);

    // Advancing +29s must NOT dispatch remaining backlog yet.
    clock.advance_ms(29_000);
    let b_early = engine.step_once();
    assert_eq!(b_early.dispatched_count, 0);
    assert!(b_early.has_remaining_backlog);

    // Advancing remaining +1s (total +30s): script transient ServerUnavailable on 4th item!
    clock.advance_ms(1_000);
    backend.push_next_result(Err(NotificationDeliveryError::ServerUnavailable(
        "daemon_restarting".to_owned(),
    )));
    let b2 = engine.step_once();
    assert_eq!(b2.failed_count, 1);
    assert_eq!(b2.dispatched_count, 1, "5th promise succeeds cleanly");
    assert_eq!(backend.sent_requests().len(), 4);

    // Inspect retry state of failed 4th promise (15s initial backoff).
    let failed_id = &ids[3];
    let st = service
        .get_reminder_state_blocking(failed_id)
        .unwrap()
        .expect("retry state persisted");
    assert!(!st.reminder_presented);
    assert_eq!(st.delivery_attempts, 1);
    assert_eq!(st.next_retry_at_ms, Some((t0 + 30_000) + 15_000));
    assert_eq!(
        st.last_delivery_error.as_deref(),
        Some("notification_server_unavailable:daemon_restarting")
    );

    // Advancing +14s still waits; +15s retries and recovers!
    clock.advance_ms(14_000);
    assert_eq!(engine.step_once().dispatched_count, 0);

    clock.advance_ms(1_000);
    let recovered = engine.step_once();
    assert_eq!(recovered.dispatched_count, 1);
    assert_eq!(recovered.failed_count, 0);
    assert_eq!(backend.sent_requests().len(), 5);

    engine.shutdown();
}

#[test]
fn scheduler_survives_sleep_resume_backward_clock_and_app_restart_without_duplicates() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let id_provider = Arc::new(MemoryIdentityKeyProvider::empty());

    let t0 = utc_ms("2026-08-10T09:00:00Z");
    let future_due = t0 + 4 * 3_600_000; // 13:00Z

    let p_id;
    {
        let svc = PromiseService::with_providers(
            db_path.clone(),
            provider.clone(),
            id_provider.clone(),
            None,
        );
        assert!(svc.initialize_blocking().ready);
        let backend = Arc::new(MockNotificationBackend::new());
        let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
        let engine = ReminderEngine::with_clock_and_config(
            svc.clone(),
            backend.clone(),
            clock.clone(),
            ReminderEngineConfig::default(),
        );

        let p = tauri::async_runtime::block_on(svc.create_promise(make_input(
            "Call courier",
            Some(future_due),
            "UTC",
        )))
        .unwrap();
        p_id = p.id;

        assert_eq!(engine.step_once().dispatched_count, 0);

        // Backward NTP wall-clock drift (-5 minutes): still does nothing and does not error.
        clock.advance_ms(-300_000);
        assert_eq!(engine.step_once().dispatched_count, 0);

        // Laptop sleep/resume +6 hours (past 13:00Z): fires once immediately!
        clock.advance_ms(6 * 3_600_000);
        let wake_report = engine.step_once();
        assert_eq!(wake_report.dispatched_count, 1);
        assert_eq!(backend.sent_requests().len(), 1);

        engine.shutdown();
        svc.shutdown();
    }

    // Reopen encrypted database and start a brand-new ReminderEngine: MUST NOT duplicate fire!
    {
        let reopened = PromiseService::with_providers(db_path, provider, id_provider, None);
        assert!(reopened.initialize_blocking().ready);
        let backend2 = Arc::new(MockNotificationBackend::new());
        let clock2 = Arc::new(ManualReminderClock::new(future_due + 10_000, "UTC"));
        let engine2 = ReminderEngine::with_clock_and_config(
            reopened.clone(),
            backend2.clone(),
            clock2,
            ReminderEngineConfig::default(),
        );

        let after_restart = engine2.step_once();
        assert_eq!(after_restart.dispatched_count, 0);
        assert_eq!(backend2.sent_requests().len(), 0);

        let rem = reopened
            .get_reminder_state_blocking(&p_id)
            .unwrap()
            .expect("presented state persists");
        assert!(rem.reminder_presented);
        assert_eq!(rem.presented_due_ms, Some(future_due));

        engine2.shutdown();
        reopened.shutdown();
    }
}

#[test]
fn scheduler_recalculates_on_vault_unlock_deadline_edit_and_import_commit() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let id_provider = Arc::new(MemoryIdentityKeyProvider::empty());

    let t0 = utc_ms("2026-09-01T10:00:00Z");
    let due_past = t0 - 60_000;

    // Pre-populate and then reopen with vault locked!
    let p_edit_id;
    {
        let svc = PromiseService::with_providers(
            db_path.clone(),
            provider.clone(),
            id_provider.clone(),
            None,
        );
        assert!(svc.initialize_blocking().ready);
        let p = tauri::async_runtime::block_on(svc.create_promise(make_input(
            "Editable report",
            Some(due_past),
            "UTC",
        )))
        .unwrap();
        p_edit_id = p.id;
        svc.shutdown();
    }

    provider.set_locked(true);
    let locked_svc = PromiseService::with_providers(db_path, provider.clone(), id_provider, None);
    assert!(!locked_svc.initialize_blocking().ready);

    let backend = Arc::new(MockNotificationBackend::new());
    let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
    let engine = ReminderEngine::with_clock_and_config(
        locked_svc.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );

    // Locked vault safely skips without crashing or dispatching.
    let r_locked = engine.step_once();
    assert!(r_locked.skipped_locked);
    assert_eq!(backend.sent_requests().len(), 0);

    // Unlock vault -> scheduler immediately fires due promise!
    provider.set_locked(false);
    let unlock_status = tauri::async_runtime::block_on(locked_svc.retry_storage_unlock()).unwrap();
    assert!(unlock_status.ready);

    let r_unlocked = engine.step_once();
    assert!(!r_unlocked.skipped_locked);
    assert_eq!(r_unlocked.dispatched_count, 1);
    assert_eq!(backend.sent_requests().len(), 1);

    // Edit deadline to a new future time -> reminder_presented resets cleanly and re-fires at new time!
    let new_due = t0 + 600_000;
    tauri::async_runtime::block_on(locked_svc.update_promise_with_due_flag(
        UpdatePromiseInput {
            id: p_edit_id.clone(),
            action_text: None,
            counterparty: None,
            owner: None,
            due_at_ms: Some(Some(new_due)),
            due_timezone: Some("UTC".to_owned()),
            due_confidence: Some(DueConfidence::Exact),
            snoozed_until_ms: None,
        },
        Some(true),
    ))
    .unwrap();
    assert!(
        locked_svc
            .get_reminder_state_blocking(&p_edit_id)
            .unwrap()
            .is_none()
    );

    assert_eq!(engine.step_once().dispatched_count, 0);
    clock.set_now_ms(new_due);
    assert_eq!(engine.step_once().dispatched_count, 1);
    assert_eq!(backend.sent_requests().len(), 2);

    // Commit an imported promise that is due right now -> scheduler dispatches it!
    let import_res =
        tauri::async_runtime::block_on(locked_svc.commit_import_review(CommitImportRequest {
            source_type: SourceType::Whatsapp,
            source_name: "chat.txt".to_owned(),
            source_hash: "deadbeef".to_owned(),
            total_messages: 1,
            candidate_count: 1,
            decisions: vec![ReviewedCandidateDecision {
                fingerprint: "fp-reminder-import-1".to_owned(),
                accept: true,
                action_text: "Send imported invoice".to_owned(),
                counterparty: Some("Aarav".to_owned()),
                owner: Some(PromiseOwner::Me),
                raw_input: Some("I'll send imported invoice right away".to_owned()),
                source_ref: Some("whatsapp:chat.txt#msg-1".to_owned()),
                due_at_ms: Some(new_due - 1_000),
                due_has_time: Some(true),
                due_timezone: Some("UTC".to_owned()),
                due_confidence: Some(DueConfidence::Exact),
            }],
        }))
        .unwrap();
    assert_eq!(import_res.accepted_count, 1);

    let r_import = engine.step_once();
    assert_eq!(r_import.dispatched_count, 1);
    assert_eq!(backend.sent_requests().len(), 3);
    assert!(
        backend.sent_requests()[2]
            .body
            .contains("Send imported invoice")
    );

    engine.shutdown();
}

#[test]
fn done_action_completes_clears_snooze_is_idempotent_and_rejects_bad_tokens() {
    let (_dir, _db, _kp, service) = setup_isolated_vault();
    let backend = Arc::new(MockNotificationBackend::new());
    let ui_sync_count = Arc::new(AtomicUsize::new(0));
    let ui_counter = ui_sync_count.clone();

    let t0 = ora_tray_lib::domain::now_unix_ms() + 60_000;
    let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
    let engine = ReminderEngine::with_clock_and_config(
        service.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );
    engine.set_ui_sync_hook(Arc::new(move || {
        ui_counter.fetch_add(1, Ordering::SeqCst);
    }));

    let p = tauri::async_runtime::block_on(service.create_promise(make_input(
        "File taxes",
        Some(t0 - 1_000),
        "UTC",
    )))
    .unwrap();
    let p_sibling = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Sibling open",
        Some(t0 + 120_000),
        "UTC",
    )))
    .unwrap();

    assert_eq!(engine.step_once().dispatched_count, 1);
    let req = backend.sent_requests().pop().unwrap();

    // 1. Invalid / empty / forged / mismatched token MUST NEVER touch any promise!
    let bad_uuid = engine.handle_notification_action(&NotificationActionEvent {
        promise_id: "not-a-uuid".to_owned(),
        delivery_token: req.delivery_token.clone(),
        action: NotificationActionKind::Done,
        os_notification_id: Some("mock-notif-1".to_owned()),
    });
    assert!(matches!(
        bad_uuid,
        ActionHandleResult::Applied(ref o) if matches!(**o, NotificationActionOutcome::InvalidMetadata(_))
    ));

    let wrong_token = engine.handle_notification_action(&NotificationActionEvent {
        promise_id: p.id.clone(),
        delivery_token: "forged-token-123".to_owned(),
        action: NotificationActionKind::Done,
        os_notification_id: Some("mock-notif-1".to_owned()),
    });
    assert!(matches!(
        wrong_token,
        ActionHandleResult::Applied(ref o) if matches!(**o, NotificationActionOutcome::DuplicateActionIgnored)
    ));
    assert_eq!(
        service.get_promise_blocking(&p.id).unwrap().status,
        PromiseStatus::Open
    );

    // 2. Real Done action via OS notification callback succeeds cleanly!
    clock.advance_ms(5_000);
    backend.trigger_action(
        &req.promise_id,
        &req.delivery_token,
        NotificationActionKind::Done,
        Some("mock-notif-1"),
    );

    let done_p = service.get_promise_blocking(&p.id).unwrap();
    assert_eq!(done_p.status, PromiseStatus::Done);
    assert_eq!(done_p.completed_at_ms, Some(t0 + 5_000));
    assert_eq!(done_p.snoozed_until_ms, None);
    assert!(
        service
            .get_reminder_state_blocking(&p.id)
            .unwrap()
            .is_none(),
        "promise_reminders row removed on Done"
    );
    assert_eq!(backend.dismissed_ids(), vec!["mock-notif-1".to_owned()]);
    assert_eq!(ui_sync_count.load(Ordering::SeqCst), 1);

    // 3. Duplicate Done click with same consumed token is ignored without error or duplicate hook!
    let dup = engine.handle_notification_action(&NotificationActionEvent {
        promise_id: req.promise_id.clone(),
        delivery_token: req.delivery_token.clone(),
        action: NotificationActionKind::Done,
        os_notification_id: Some("mock-notif-1".to_owned()),
    });
    assert!(matches!(
        dup,
        ActionHandleResult::Applied(ref o)
            if matches!(
                **o,
                NotificationActionOutcome::AlreadyDone(_)
                    | NotificationActionOutcome::DuplicateActionIgnored
            )
    ));
    assert_eq!(ui_sync_count.load(Ordering::SeqCst), 1);

    // 4. Sibling remains untouched; no duplicate fire for completed promise even hours later.
    assert_eq!(
        service.get_promise_blocking(&p_sibling.id).unwrap().status,
        PromiseStatus::Open
    );
    clock.advance_ms(30_000);
    assert_eq!(engine.step_once().dispatched_count, 0);

    // 5. Missing promise ID -> NotFound; Cancelled promise -> NotOpen.
    let missing = engine.handle_notification_action(&NotificationActionEvent {
        promise_id: uuid::Uuid::now_v7().hyphenated().to_string(),
        delivery_token: "some-token".to_owned(),
        action: NotificationActionKind::Done,
        os_notification_id: None,
    });
    assert!(matches!(
        missing,
        ActionHandleResult::Applied(ref o) if matches!(**o, NotificationActionOutcome::NotFound(_))
    ));

    let p_cancel = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Cancelled one",
        Some(t0 + 20_000),
        "UTC",
    )))
    .unwrap();
    clock.set_now_ms(t0 + 20_000);
    // Cancel after scheduler presented it
    assert_eq!(engine.step_once().dispatched_count, 1);
    let req_c = backend.sent_requests().pop().unwrap();
    tauri::async_runtime::block_on(service.cancel_promise(p_cancel.id.clone())).unwrap();
    // Simulate a late action arriving referencing a cancelled promise via mismatched token vs cancelled check
    let late_after_cancel = engine.handle_notification_action(&NotificationActionEvent {
        promise_id: req_c.promise_id,
        delivery_token: req_c.delivery_token,
        action: NotificationActionKind::Done,
        os_notification_id: None,
    });
    assert!(matches!(
        late_after_cancel,
        ActionHandleResult::Applied(ref o)
            if matches!(**o, NotificationActionOutcome::NotOpen { status: PromiseStatus::Cancelled, .. } | NotificationActionOutcome::DuplicateActionIgnored)
    ));

    engine.shutdown();
}

#[test]
fn snooze_one_hour_persists_across_restart_prevents_double_snooze_and_refires_at_horizon() {
    let dir = TempDir::new().unwrap();
    let db_path = dir.path().join(DB_FILENAME);
    let provider = Arc::new(MemoryKeyProvider::empty());
    let id_provider = Arc::new(MemoryIdentityKeyProvider::empty());

    let t0 = utc_ms("2026-11-15T09:00:00Z");
    let orig_due = t0 - 10_000;
    let snooze_click_time = t0 + 12_000;
    let expected_snooze_until = snooze_click_time + DEFAULT_SNOOZE_DURATION_MS; // exact +1h UTC

    let promise_id;
    let first_token;
    {
        let svc = PromiseService::with_providers(
            db_path.clone(),
            provider.clone(),
            id_provider.clone(),
            None,
        );
        assert!(svc.initialize_blocking().ready);
        let backend = Arc::new(MockNotificationBackend::new());
        let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
        let engine = ReminderEngine::with_clock_and_config(
            svc.clone(),
            backend.clone(),
            clock.clone(),
            ReminderEngineConfig::default(),
        );

        let raw = tauri::async_runtime::block_on(svc.create_promise(make_input(
            "Prepare board slide deck",
            Some(orig_due),
            "UTC",
        )))
        .unwrap();
        // Verify date-only flag stays intact across snooze!
        let p = tauri::async_runtime::block_on(svc.update_promise_with_due_flag(
            UpdatePromiseInput {
                id: raw.id,
                action_text: None,
                counterparty: None,
                owner: None,
                due_at_ms: None,
                due_timezone: None,
                due_confidence: None,
                snoozed_until_ms: None,
            },
            Some(false),
        ))
        .unwrap();
        promise_id = p.id.clone();

        assert_eq!(engine.step_once().dispatched_count, 1);
        let req1 = backend.sent_requests().pop().unwrap();
        first_token = req1.delivery_token.clone();

        clock.set_now_ms(snooze_click_time);
        backend.trigger_action(
            &req1.promise_id,
            &req1.delivery_token,
            NotificationActionKind::SnoozeOneHour,
            Some("mock-notif-1"),
        );

        // Duplicate Snooze invocation with the same delivery_token MUST NOT double-snooze +2h!
        let dup_snooze = engine.handle_notification_action(&NotificationActionEvent {
            promise_id: req1.promise_id.clone(),
            delivery_token: first_token.clone(),
            action: NotificationActionKind::SnoozeOneHour,
            os_notification_id: Some("mock-notif-1".to_owned()),
        });
        assert!(matches!(
            dup_snooze,
            ActionHandleResult::Applied(ref o) if matches!(**o, NotificationActionOutcome::DuplicateActionIgnored)
        ));

        let after_snooze = svc.get_promise_blocking(&promise_id).unwrap();
        assert_eq!(after_snooze.snoozed_until_ms, Some(expected_snooze_until));
        assert_eq!(
            after_snooze.due_at_ms,
            Some(orig_due),
            "original due_at_ms preserved"
        );
        assert!(
            !after_snooze.due_has_time,
            "original due_has_time preserved"
        );
        assert_eq!(
            after_snooze.snoozed_until_ms.unwrap() - snooze_click_time,
            3_600_000
        );

        engine.shutdown();
        svc.shutdown();
    }

    // Reopen Vault & Engine: snoozed state MUST persist cleanly across restarts!
    {
        let svc2 = PromiseService::with_providers(db_path, provider, id_provider, None);
        assert!(svc2.initialize_blocking().ready);
        let backend2 = Arc::new(MockNotificationBackend::new());
        let clock2 = Arc::new(ManualReminderClock::new(
            expected_snooze_until - 5_000,
            "UTC",
        ));
        let engine2 = ReminderEngine::with_clock_and_config(
            svc2.clone(),
            backend2.clone(),
            clock2.clone(),
            ReminderEngineConfig::default(),
        );

        // 5s before snooze expires: NOTHING fires and next wakeup targets expected_snooze_until!
        let before = engine2.step_once();
        assert_eq!(before.dispatched_count, 0);
        assert_eq!(before.next_wakeup_ms, Some(expected_snooze_until));
        assert!(backend2.sent_requests().is_empty());

        // Exact snooze expiration: re-fires ONCE with a brand-new delivery_token!
        clock2.set_now_ms(expected_snooze_until);
        let at_horizon = engine2.step_once();
        assert_eq!(at_horizon.dispatched_count, 1);
        let req2 = backend2.sent_requests().pop().unwrap();
        assert_ne!(req2.delivery_token, first_token);

        // Second sequential snooze (+1h) works seamlessly!
        let second_click = expected_snooze_until + 2_000;
        clock2.set_now_ms(second_click);
        backend2.trigger_action(
            &req2.promise_id,
            &req2.delivery_token,
            NotificationActionKind::SnoozeOneHour,
            Some("mock-notif-1"),
        );
        let snoozed_twice = svc2.get_promise_blocking(&promise_id).unwrap();
        assert_eq!(
            snoozed_twice.snoozed_until_ms,
            Some(second_click + DEFAULT_SNOOZE_DURATION_MS)
        );

        // Advance to second snooze horizon, trigger Done -> clears snoozed_until_ms & reminder row!
        clock2.set_now_ms(second_click + DEFAULT_SNOOZE_DURATION_MS);
        assert_eq!(engine2.step_once().dispatched_count, 1);
        let req3 = backend2.sent_requests().pop().unwrap();
        backend2.trigger_action(
            &req3.promise_id,
            &req3.delivery_token,
            NotificationActionKind::Done,
            Some("mock-notif-2"),
        );

        let completed = svc2.get_promise_blocking(&promise_id).unwrap();
        assert_eq!(completed.status, PromiseStatus::Done);
        assert_eq!(completed.snoozed_until_ms, None);
        assert!(
            svc2.get_reminder_state_blocking(&promise_id)
                .unwrap()
                .is_none()
        );

        // Snooze attempt on already-Done promise fails safely without changing anything.
        let snooze_after_done = engine2.handle_notification_action(&NotificationActionEvent {
            promise_id: req3.promise_id,
            delivery_token: "another-token".to_owned(),
            action: NotificationActionKind::SnoozeOneHour,
            os_notification_id: None,
        });
        assert!(matches!(
            snooze_after_done,
            ActionHandleResult::Applied(ref o)
                if matches!(
                    **o,
                    NotificationActionOutcome::AlreadyDone(_)
                        | NotificationActionOutcome::NotOpen { .. }
                        | NotificationActionOutcome::DuplicateActionIgnored
                )
        ));
        let unchanged = svc2.get_promise_blocking(&promise_id).unwrap();
        assert_eq!(unchanged.status, PromiseStatus::Done);
        assert_eq!(unchanged.snoozed_until_ms, None);

        engine2.shutdown();
        svc2.shutdown();
    }
}

#[test]
fn notification_adapter_verifies_capabilities_headless_absence_privacy_and_payload_codec() {
    let (_dir, _db, _kp, service) = setup_isolated_vault();
    let backend = Arc::new(MockNotificationBackend::new());

    let t0 = utc_ms("2026-12-01T12:00:00Z");
    let clock = Arc::new(ManualReminderClock::new(t0, "UTC"));
    // Notice NO ui_sync_hook is registered here: models destroyed/absent WebView state cleanly!
    let engine = ReminderEngine::with_clock_and_config(
        service.clone(),
        backend.clone(),
        clock.clone(),
        ReminderEngineConfig::default(),
    );

    // Report missing 'actions' capability -> notification delivery fails safely without dropping promise.
    backend.set_capabilities(NotificationCapabilityStatus {
        backend: "MockNotificationBackend".to_owned(),
        available: true,
        actions_supported: false,
        message: "Daemon missing actions capability".to_owned(),
        last_error: Some("notification_actions_unsupported".to_owned()),
    });
    assert!(!engine.notification_status().actions_supported);

    let p = tauri::async_runtime::block_on(service.create_promise(make_input(
        "Ship Q4 financial appendix",
        Some(t0 - 5_000),
        "UTC",
    )))
    .unwrap();

    // Restrained content verification: no raw_input secrets or filesystem source_ref paths!
    let (title, body) = build_notification_content(&p);
    assert_eq!(title, "Ora — Promise due");
    assert_eq!(body, "Ship Q4 financial appendix · For Yash");
    assert!(!body.contains("/tmp/private"));
    assert!(!body.contains("/home/alice"));

    let fail_report = engine.step_once();
    assert_eq!(fail_report.failed_count, 1);
    assert!(backend.sent_requests().is_empty());

    // Restore healthy capability & advance past 15s backoff -> delivers and handles Done headless!
    backend.set_capabilities(NotificationCapabilityStatus {
        backend: "MockNotificationBackend".to_owned(),
        available: true,
        actions_supported: true,
        message: "Ready".to_owned(),
        last_error: None,
    });
    clock.advance_ms(16_000);
    let ok_report = engine.step_once();
    assert_eq!(ok_report.dispatched_count, 1);
    let sent = backend.sent_requests().pop().unwrap();
    backend.clear_sent();

    backend.trigger_action(
        &sent.promise_id,
        &sent.delivery_token,
        NotificationActionKind::Done,
        Some("mock-notif-1"),
    );
    assert_eq!(
        service.get_promise_blocking(&p.id).unwrap().status,
        PromiseStatus::Done
    );

    // Verify Windows opaque toast activation payload encoder/decoder strict validation.
    let encoded_done =
        encode_action_payload(NotificationActionKind::Done, &p.id, &sent.delivery_token);
    let encoded_snooze = encode_action_payload(
        NotificationActionKind::SnoozeOneHour,
        &p.id,
        &sent.delivery_token,
    );
    assert_eq!(
        decode_action_payload(&encoded_done),
        Some((
            NotificationActionKind::Done,
            p.id.clone(),
            sent.delivery_token.clone()
        ))
    );
    assert_eq!(
        decode_action_payload(&encoded_snooze),
        Some((
            NotificationActionKind::SnoozeOneHour,
            p.id,
            sent.delivery_token
        ))
    );
    assert_eq!(decode_action_payload("ora:v1:done:not-uuid:tok"), None);
    assert_eq!(
        decode_action_payload("ora:v1:unknown:01900000-0000-7000-8000-000000000000:tok"),
        None
    );
    assert_eq!(
        decode_action_payload("ora:v1:done:01900000-0000-7000-8000-000000000000:"),
        None
    );
    assert_eq!(decode_action_payload("random-launch-arg"), None);

    engine.shutdown();
}
