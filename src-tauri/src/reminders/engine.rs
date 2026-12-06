use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use uuid::Uuid;

use crate::domain::{
    NotificationActionKind, NotificationActionOutcome, NotificationCapabilityStatus,
};
use crate::notifications::{
    NotificationActionEvent, NotificationBackend, NotificationRequest, build_notification_content,
};
use crate::services::PromiseService;

use super::schedule::{
    ReminderClock, ReminderEngineConfig, SystemReminderClock, evaluate_scheduler_plan,
};

pub type NotificationCallbackHook = Arc<dyn Fn() + Send + Sync>;

/// Outcome metrics for one evaluation cycle of [`ReminderEngine::step_once`].
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct StepReport {
    pub evaluated_count: usize,
    pub dispatched_count: usize,
    pub failed_count: usize,
    pub has_remaining_backlog: bool,
    pub next_wakeup_ms: Option<i64>,
    pub skipped_locked: bool,
}

/// Summary of applying one notification action callback cleanly inside Rust.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActionHandleResult {
    Applied(Box<NotificationActionOutcome>),
    StorageUnavailable(String),
}

#[derive(Default)]
struct WakeupState {
    dirty: bool,
    user_mutated: bool,
    stagger_until_ms: Option<i64>,
    cached_next_wakeup_ms: Option<i64>,
    cached_tz: Option<String>,
    last_wall_check_ms: Option<i64>,
}

/// Persistent event-driven Rust reminder scheduler running independently of the lazy WebView.
#[derive(Clone)]
pub struct ReminderEngine {
    inner: Arc<ReminderEngineInner>,
}

struct ReminderEngineInner {
    promises: PromiseService,
    backend: Arc<dyn NotificationBackend>,
    clock: Arc<dyn ReminderClock>,
    config: ReminderEngineConfig,
    wake: (Mutex<WakeupState>, Condvar),
    ui_sync_hook: Mutex<Option<NotificationCallbackHook>>,
    shutdown: AtomicBool,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl ReminderEngine {
    pub fn new(promises: PromiseService, backend: Arc<dyn NotificationBackend>) -> Self {
        Self::with_clock_and_config(
            promises,
            backend,
            Arc::new(SystemReminderClock),
            ReminderEngineConfig::default(),
        )
    }

    pub fn with_clock_and_config(
        promises: PromiseService,
        backend: Arc<dyn NotificationBackend>,
        clock: Arc<dyn ReminderClock>,
        config: ReminderEngineConfig,
    ) -> Self {
        let engine = Self {
            inner: Arc::new(ReminderEngineInner {
                promises: promises.clone(),
                backend: Arc::clone(&backend),
                clock,
                config,
                wake: (Mutex::new(WakeupState::default()), Condvar::new()),
                ui_sync_hook: Mutex::new(None),
                shutdown: AtomicBool::new(false),
                worker: Mutex::new(None),
            }),
        };

        // Register native Rust notification action callback BEFORE any notification can be sent.
        let engine_for_cb = engine.clone();
        backend.register_action_handler(Arc::new(move |event| {
            let _ = engine_for_cb.handle_notification_action(&event);
        }));

        // Wake the scheduler immediately whenever storage unlocks or promises are mutated.
        let engine_for_change = engine.clone();
        promises.register_change_listener(Arc::new(move || {
            engine_for_change.notify_schedule_changed(true);
        }));

        engine
    }

    /// Sets an optional non-invasive hook invoked after a native notification modifies data,
    /// allowing an already-open panel to refresh without ever opening a closed/destroyed WebView.
    pub fn set_ui_sync_hook(&self, hook: NotificationCallbackHook) {
        *self
            .inner
            .ui_sync_hook
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(hook);
    }

    /// Starts the single background event-driven reminder scheduler thread once.
    pub fn start(&self) {
        let mut guard = self
            .inner
            .worker
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if guard.is_some() || self.inner.shutdown.load(Ordering::Acquire) {
            return;
        }

        let this = self.clone();
        if let Ok(handle) = thread::Builder::new()
            .name("ora-reminder-engine".to_owned())
            .spawn(move || this.scheduler_loop())
        {
            *guard = Some(handle);
        }
    }

    /// Immediately wakes the scheduler thread to recalculate eligibility and wait timers.
    pub fn notify_schedule_changed(&self, clear_overdue_stagger: bool) {
        let (lock, cvar) = &self.inner.wake;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        state.dirty = true;
        if clear_overdue_stagger {
            state.user_mutated = true;
            state.stagger_until_ms = None;
        }
        cvar.notify_all();
    }

    /// Queries non-sensitive notification backend capability and error diagnostics cleanly.
    pub fn notification_status(&self) -> NotificationCapabilityStatus {
        self.inner.backend.capabilities()
    }

    /// Evaluates one deterministic scheduling cycle and returns its structured report.
    pub fn step_once(&self) -> StepReport {
        if self.inner.shutdown.load(Ordering::Acquire) {
            return StepReport::default();
        }

        if !self.inner.promises.is_ready_cached() {
            return StepReport {
                skipped_locked: true,
                ..StepReport::default()
            };
        }

        let Ok(records) = self.inner.promises.list_eligible_reminders_blocking() else {
            return StepReport {
                skipped_locked: true,
                ..StepReport::default()
            };
        };

        let now_ms = self.inner.clock.now_unix_ms();
        let local_tz = self.inner.clock.local_timezone();

        let stagger_until_ms = {
            let (lock, _) = &self.inner.wake;
            lock.lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .stagger_until_ms
        };

        let plan = evaluate_scheduler_plan(
            &records,
            now_ms,
            &local_tz,
            stagger_until_ms,
            &self.inner.config,
        );

        let mut dispatched_count = 0usize;
        let mut failed_count = 0usize;

        for item in &plan.dispatch_now {
            if self.inner.shutdown.load(Ordering::Acquire) {
                break;
            }

            let delivery_token = Uuid::now_v7().hyphenated().to_string();
            let claimed = match self.inner.promises.claim_due_reminder_dispatch_blocking(
                &item.promise.id,
                item.target_trigger_ms,
                now_ms,
                &delivery_token,
            ) {
                Ok(Some(prev_os_id)) => prev_os_id,
                Ok(None) | Err(_) => continue,
            };

            let (title, body) = build_notification_content(&item.promise);
            let req = NotificationRequest {
                promise_id: item.promise.id.clone(),
                delivery_token: delivery_token.clone(),
                replaces_os_id: claimed,
                title,
                body,
            };

            match self.inner.backend.send(&req) {
                Ok(receipt) => {
                    dispatched_count += 1;
                    let _ = self
                        .inner
                        .promises
                        .record_reminder_delivery_result_blocking(
                            &item.promise.id,
                            &delivery_token,
                            Some(&receipt.os_notification_id),
                            None,
                            now_ms,
                            None,
                        );
                }
                Err(err) => {
                    failed_count += 1;
                    let backoff = self
                        .inner
                        .config
                        .retry_backoff_ms(item.previous_attempts.saturating_add(1));
                    let next_retry = now_ms.saturating_add(backoff);
                    let err_code = err.safe_code();
                    eprintln!(
                        "[ora] notification delivery deferred (promise_id={}, reason={err_code})",
                        item.promise.id
                    );
                    let _ = self
                        .inner
                        .promises
                        .record_reminder_delivery_result_blocking(
                            &item.promise.id,
                            &delivery_token,
                            None,
                            Some(&err_code),
                            now_ms,
                            Some(next_retry),
                        );
                }
            }
        }

        let next_stagger_until_ms = if !plan.dispatch_now.is_empty() && plan.has_remaining_backlog {
            Some(now_ms.saturating_add(self.inner.config.overdue_stagger_ms))
        } else if let Some(existing_until) = stagger_until_ms
            && now_ms < existing_until
            && plan.has_remaining_backlog
        {
            Some(existing_until)
        } else if plan.has_remaining_backlog {
            Some(now_ms.saturating_add(self.inner.config.overdue_stagger_ms))
        } else {
            None
        };

        // Compute the refreshed wakeup horizon after any error retry timestamps were recorded.
        let mut next_wakeup_ms = plan.next_wakeup_ms;
        if failed_count > 0
            && let Ok(refreshed) = self.inner.promises.list_eligible_reminders_blocking()
        {
            let refreshed_plan = evaluate_scheduler_plan(
                &refreshed,
                now_ms,
                &local_tz,
                next_stagger_until_ms,
                &self.inner.config,
            );
            next_wakeup_ms = refreshed_plan.next_wakeup_ms;
        }

        {
            let (lock, _) = &self.inner.wake;
            let mut state = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state.dirty = false;
            state.user_mutated = false;
            state.stagger_until_ms = next_stagger_until_ms;
            state.cached_next_wakeup_ms = next_wakeup_ms;
            state.cached_tz = Some(local_tz);
            state.last_wall_check_ms = Some(now_ms);
        }

        StepReport {
            evaluated_count: records.len(),
            dispatched_count,
            failed_count,
            has_remaining_backlog: plan.has_remaining_backlog,
            next_wakeup_ms,
            skipped_locked: false,
        }
    }

    /// Processes a native OS notification action (`Done` / `Snooze 1 hour`) cleanly in Rust
    /// without launching or activating any WebView window.
    pub fn handle_notification_action(
        &self,
        event: &NotificationActionEvent,
    ) -> ActionHandleResult {
        let action_now = self.inner.clock.now_unix_ms();
        let res = match event.action {
            NotificationActionKind::Done => self.inner.promises.apply_notification_done_blocking(
                &event.promise_id,
                &event.delivery_token,
                action_now,
            ),
            NotificationActionKind::SnoozeOneHour => {
                self.inner.promises.apply_notification_snooze_blocking(
                    &event.promise_id,
                    &event.delivery_token,
                    action_now,
                    self.inner.config.snooze_duration_ms,
                )
            }
        };

        match res {
            Ok(outcome) => {
                match &outcome {
                    NotificationActionOutcome::Completed(_)
                    | NotificationActionOutcome::Snoozed(_) => {
                        if let Some(os_id) = event.os_notification_id.as_deref() {
                            self.inner.backend.dismiss(os_id);
                        }
                        if let Some(hook) = self
                            .inner
                            .ui_sync_hook
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner)
                            .clone()
                        {
                            hook();
                        }
                    }
                    NotificationActionOutcome::AlreadyDone(_) => {
                        if let Some(os_id) = event.os_notification_id.as_deref() {
                            self.inner.backend.dismiss(os_id);
                        }
                    }
                    _ => {}
                }
                ActionHandleResult::Applied(Box::new(outcome))
            }
            Err(err) => ActionHandleResult::StorageUnavailable(err.to_user_message()),
        }
    }

    pub fn shutdown(&self) {
        self.inner.shutdown.store(true, Ordering::Release);
        {
            let (_, cvar) = &self.inner.wake;
            cvar.notify_all();
        }
        if let Ok(mut guard) = self.inner.worker.lock()
            && let Some(handle) = guard.take()
        {
            let _ = handle.join();
        }
        self.inner.backend.shutdown();
    }

    fn scheduler_loop(&self) {
        while !self.inner.shutdown.load(Ordering::Acquire) {
            if self.should_evaluate_now() {
                let _ = self.step_once();
            }

            let wait_for = self.next_sleep_duration();
            let (lock, cvar) = &self.inner.wake;
            let guard = lock
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if self.inner.shutdown.load(Ordering::Acquire) {
                break;
            }
            if guard.dirty {
                continue;
            }
            let _ = cvar.wait_timeout(guard, wait_for);
        }
    }

    fn should_evaluate_now(&self) -> bool {
        if !self.inner.promises.is_ready_cached() {
            return false;
        }
        let now_ms = self.inner.clock.now_unix_ms();
        let tz = self.inner.clock.local_timezone();

        let (lock, _) = &self.inner.wake;
        let mut state = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);

        if state.dirty || state.last_wall_check_ms.is_none() {
            return true;
        }
        if state.cached_tz.as_deref() != Some(tz.as_str()) {
            return true;
        }
        if state.cached_next_wakeup_ms.is_some_and(|w| now_ms >= w) {
            return true;
        }
        if let Some(prev_now) = state.last_wall_check_ms {
            let delta = now_ms - prev_now;
            if delta < 0 || delta >= self.inner.config.sleep_resume_jump_threshold_ms {
                return true;
            }
        }
        state.last_wall_check_ms = Some(now_ms);
        false
    }

    fn next_sleep_duration(&self) -> Duration {
        let cap = self.inner.config.max_sleep_check_interval;
        if !self.inner.promises.is_ready_cached() {
            return cap;
        }
        let now_ms = self.inner.clock.now_unix_ms();
        let (lock, _) = &self.inner.wake;
        let next_ms = lock
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .cached_next_wakeup_ms;
        let Some(target) = next_ms else {
            return cap;
        };
        let remaining_ms = target.saturating_sub(now_ms);
        if remaining_ms <= 0 {
            Duration::from_millis(50)
        } else {
            Duration::from_millis(u64::try_from(remaining_ms).unwrap_or(u64::MAX)).min(cap)
        }
    }
}
