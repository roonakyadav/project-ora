use std::sync::Mutex;
use std::time::Duration;

use jiff::Timestamp;
use jiff::civil::Time;
use jiff::tz::TimeZone;

use crate::domain::{
    DEFAULT_DATE_ONLY_REMINDER_HOUR, DEFAULT_SNOOZE_DURATION_MS, EligibleReminderRecord, Promise,
    PromiseStatus, now_unix_ms,
};

pub const DEFAULT_MAX_BATCH_SIZE: usize = 3;
pub const DEFAULT_OVERDUE_STAGGER_MS: i64 = 30_000;
pub const DEFAULT_MAX_SLEEP_GRANULARITY: Duration = Duration::from_secs(60);
pub const RETRY_BACKOFF_STEPS_MS: &[i64] = &[15_000, 30_000, 60_000, 300_000, 900_000];

/// Abstract clock + host timezone provider allowing deterministic fake-clock scheduler tests.
pub trait ReminderClock: Send + Sync {
    fn now_unix_ms(&self) -> i64;
    fn local_timezone(&self) -> String;
}

/// Production OS clock querying `SystemTime` and `iana_time_zone::get_timezone()`.
#[derive(Debug, Default)]
pub struct SystemReminderClock;

impl ReminderClock for SystemReminderClock {
    fn now_unix_ms(&self) -> i64 {
        now_unix_ms()
    }

    fn local_timezone(&self) -> String {
        iana_time_zone::get_timezone()
            .ok()
            .filter(|tz| !tz.trim().is_empty() && TimeZone::get(tz).is_ok())
            .unwrap_or_else(|| "UTC".to_owned())
    }
}

/// Deterministic test/harness clock supporting manual advance, sleep jumps, backward wall-clock
/// shifts, and live timezone switches.
#[derive(Debug)]
pub struct ManualReminderClock {
    inner: Mutex<(i64, String)>,
}

impl ManualReminderClock {
    pub fn new(initial_now_ms: i64, tz_name: impl Into<String>) -> Self {
        Self {
            inner: Mutex::new((initial_now_ms, tz_name.into())),
        }
    }

    pub fn set_now_ms(&self, now_ms: i64) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.0 = now_ms;
    }

    pub fn advance_ms(&self, delta_ms: i64) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.0 = g.0.saturating_add(delta_ms);
    }

    pub fn set_timezone(&self, tz_name: impl Into<String>) {
        let mut g = self
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        g.1 = tz_name.into();
    }
}

impl ReminderClock for ManualReminderClock {
    fn now_unix_ms(&self) -> i64 {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .0
    }

    fn local_timezone(&self) -> String {
        self.inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .1
            .clone()
    }
}

/// Configurable scheduler policy bounds (overdue batch throttling, snooze duration, retries).
#[derive(Debug, Clone)]
pub struct ReminderEngineConfig {
    pub snooze_duration_ms: i64,
    pub max_batch_size: usize,
    pub overdue_stagger_ms: i64,
    pub max_sleep_check_interval: Duration,
    pub sleep_resume_jump_threshold_ms: i64,
}

impl Default for ReminderEngineConfig {
    fn default() -> Self {
        Self {
            snooze_duration_ms: DEFAULT_SNOOZE_DURATION_MS,
            max_batch_size: DEFAULT_MAX_BATCH_SIZE,
            overdue_stagger_ms: DEFAULT_OVERDUE_STAGGER_MS,
            max_sleep_check_interval: DEFAULT_MAX_SLEEP_GRANULARITY,
            sleep_resume_jump_threshold_ms: 75_000,
        }
    }
}

impl ReminderEngineConfig {
    pub fn retry_backoff_ms(&self, delivery_attempts: u32) -> i64 {
        let idx = delivery_attempts.saturating_sub(1) as usize;
        RETRY_BACKOFF_STEPS_MS
            .get(idx)
            .copied()
            .unwrap_or(*RETRY_BACKOFF_STEPS_MS.last().unwrap_or(&900_000))
    }
}

/// Resolved eligible due reminder item ready for notification dispatch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DueDispatchItem {
    pub promise: Promise,
    pub target_trigger_ms: i64,
    pub is_retry: bool,
    pub previous_attempts: u32,
}

/// Deterministic output of evaluating all eligible open reminders at `(now_ms, local_tz)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SchedulerPlan {
    pub dispatch_now: Vec<DueDispatchItem>,
    pub has_remaining_backlog: bool,
    pub next_wakeup_ms: Option<i64>,
}

/// Computes the effective UTC millisecond reminder trigger timestamp for a promise without ever
/// altering stored date-only deadlines (`due_has_time = false` defaults to 09:00 local time).
pub fn compute_effective_reminder_trigger_ms(
    promise: &Promise,
    local_tz_name: &str,
) -> Option<i64> {
    if promise.status != PromiseStatus::Open {
        return None;
    }

    if let Some(snooze_ms) = promise.snoozed_until_ms {
        return (snooze_ms >= 0).then_some(snooze_ms);
    }

    let due_ms = promise.due_at_ms?;
    if due_ms < 0 {
        return None;
    }

    if promise.due_has_time {
        return Some(due_ms);
    }

    // Date-only policy: resolve calendar date in source due_timezone, then schedule at 09:00 local
    // timezone cleanly across DST transitions and midnight boundaries without editing stored fields.
    let due_tz = TimeZone::get(&promise.due_timezone).unwrap_or(TimeZone::UTC);
    let ts = Timestamp::from_millisecond(due_ms).ok()?;
    let due_date = ts.to_zoned_datetime(due_tz).date();

    let local_tz = TimeZone::get(local_tz_name).unwrap_or(TimeZone::UTC);
    let civil_0900 = due_date.to_datetime(Time::constant(DEFAULT_DATE_ONLY_REMINDER_HOUR, 0, 0, 0));
    let trigger_ts = local_tz
        .to_ambiguous_timestamp(civil_0900)
        .compatible()
        .ok()?;
    let trigger_ms = trigger_ts.as_millisecond();
    (trigger_ms >= 0).then_some(trigger_ms)
}

/// Evaluates eligible reminders deterministically into an immediate bounded dispatch batch and
/// the exact next wake-up UTC timestamp (`None` when nothing future/retryable is pending).
pub fn evaluate_scheduler_plan(
    records: &[EligibleReminderRecord],
    now_ms: i64,
    local_tz_name: &str,
    stagger_until_ms: Option<i64>,
    config: &ReminderEngineConfig,
) -> SchedulerPlan {
    let mut ready_candidates: Vec<DueDispatchItem> = Vec::new();
    let mut earliest_future_ms: Option<i64> = None;

    for rec in records {
        let Some(target_trigger_ms) =
            compute_effective_reminder_trigger_ms(&rec.promise, local_tz_name)
        else {
            continue;
        };

        if let Some(ref rem) = rec.reminder {
            if rem.reminder_presented && rem.presented_due_ms == Some(target_trigger_ms) {
                continue;
            }
            if let Some(retry_at) = rem.next_retry_at_ms {
                if retry_at <= now_ms {
                    ready_candidates.push(DueDispatchItem {
                        promise: rec.promise.clone(),
                        target_trigger_ms,
                        is_retry: true,
                        previous_attempts: rem.delivery_attempts,
                    });
                } else {
                    record_earliest(&mut earliest_future_ms, retry_at);
                }
                continue;
            }
        }

        if target_trigger_ms <= now_ms {
            let attempts = rec.reminder.as_ref().map_or(0, |r| r.delivery_attempts);
            ready_candidates.push(DueDispatchItem {
                promise: rec.promise.clone(),
                target_trigger_ms,
                is_retry: false,
                previous_attempts: attempts,
            });
        } else {
            record_earliest(&mut earliest_future_ms, target_trigger_ms);
        }
    }

    // Oldest triggers first, fresh reminders ahead of error retries, deterministic UUID tie-break.
    ready_candidates.sort_by(|a, b| {
        a.is_retry
            .cmp(&b.is_retry)
            .then_with(|| a.target_trigger_ms.cmp(&b.target_trigger_ms))
            .then_with(|| a.promise.id.cmp(&b.promise.id))
    });

    if let Some(until_ms) = stagger_until_ms
        && now_ms < until_ms
        && !ready_candidates.is_empty()
    {
        record_earliest(&mut earliest_future_ms, until_ms);
        return SchedulerPlan {
            dispatch_now: Vec::new(),
            has_remaining_backlog: true,
            next_wakeup_ms: earliest_future_ms,
        };
    }

    let limit = config.max_batch_size.max(1);
    let has_remaining_backlog = ready_candidates.len() > limit;
    if has_remaining_backlog {
        ready_candidates.truncate(limit);
        record_earliest(
            &mut earliest_future_ms,
            now_ms.saturating_add(config.overdue_stagger_ms),
        );
    }

    SchedulerPlan {
        dispatch_now: ready_candidates,
        has_remaining_backlog,
        next_wakeup_ms: earliest_future_ms,
    }
}

fn record_earliest(slot: &mut Option<i64>, candidate_ms: i64) {
    match slot {
        Some(cur) if *cur <= candidate_ms => {}
        _ => *slot = Some(candidate_ms),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::domain::{DueConfidence, PromiseOwner, PromiseReminderState, SourceType};

    fn make_promise(id: &str, due_at_ms: Option<i64>, due_has_time: bool, due_tz: &str) -> Promise {
        Promise {
            id: id.to_owned(),
            action_text: "Send update".to_owned(),
            counterparty: Some("Yash".to_owned()),
            owner: PromiseOwner::Me,
            raw_input: "Send update".to_owned(),
            source_type: SourceType::Manual,
            source_ref: None,
            due_at_ms,
            due_has_time,
            due_timezone: due_tz.to_owned(),
            due_confidence: if due_at_ms.is_some() {
                DueConfidence::Exact
            } else {
                DueConfidence::None
            },
            status: PromiseStatus::Open,
            created_at_ms: 1_000,
            updated_at_ms: 1_000,
            completed_at_ms: None,
            snoozed_until_ms: None,
            import_fingerprint: None,
        }
    }

    #[test]
    fn date_only_triggers_at_0900_local_and_respects_dst_without_mutating_promise() {
        // 2026-03-08 is US Spring Forward DST in America/New_York; 2026-03-08 18:00 EST -> 23:00 UTC.
        let due_anchor = Timestamp::from_millisecond(1_772_996_400_000)
            .expect("valid ts")
            .as_millisecond();
        let mut p = make_promise(
            "01930000-0000-7000-8000-000000000001",
            Some(due_anchor),
            false,
            "UTC",
        );
        // 2026-03-08 18:00 UTC
        p.due_at_ms = Some(
            "2026-03-08T18:00:00Z"
                .parse::<Timestamp>()
                .unwrap()
                .as_millisecond(),
        );

        let trigger = compute_effective_reminder_trigger_ms(&p, "America/New_York").unwrap();
        // 2026-03-08 09:00 EDT (-04:00 after 02:00 spring forward!) == 13:00:00Z!
        let expected = "2026-03-08T13:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_millisecond();
        assert_eq!(trigger, expected);
        assert!(!p.due_has_time);

        // Moving to UTC resolves 2026-03-08 09:00 UTC dynamically.
        let trigger_utc = compute_effective_reminder_trigger_ms(&p, "UTC").unwrap();
        let expected_utc = "2026-03-08T09:00:00Z"
            .parse::<Timestamp>()
            .unwrap()
            .as_millisecond();
        assert_eq!(trigger_utc, expected_utc);
    }

    #[test]
    fn timed_snooze_done_cancelled_and_overdue_batch_ordering() {
        let t0 = 1_765_000_000_000i64;
        let p_done = {
            let mut p = make_promise(
                "01930000-0000-7000-8000-000000000001",
                Some(t0 - 5_000),
                true,
                "UTC",
            );
            p.status = PromiseStatus::Done;
            p
        };
        let p_cancel = {
            let mut p = make_promise(
                "01930000-0000-7000-8000-000000000002",
                Some(t0 - 5_000),
                true,
                "UTC",
            );
            p.status = PromiseStatus::Cancelled;
            p
        };
        let p_no_due = make_promise("01930000-0000-7000-8000-000000000003", None, false, "UTC");
        let mut p_snoozed = make_promise(
            "01930000-0000-7000-8000-000000000004",
            Some(t0 - 10_000),
            true,
            "UTC",
        );
        p_snoozed.snoozed_until_ms = Some(t0 + 3_600_000);

        let p_already = make_promise(
            "01930000-0000-7000-8000-000000000005",
            Some(t0 - 1_000),
            true,
            "UTC",
        );
        let already_rem = PromiseReminderState {
            promise_id: p_already.id.clone(),
            reminder_presented: true,
            presented_due_ms: Some(t0 - 1_000),
            last_notified_at_ms: Some(t0 - 1_000),
            delivery_attempts: 1,
            next_retry_at_ms: None,
            last_delivery_error: None,
            active_delivery_token: Some("tok".to_owned()),
            os_notification_id: Some("1".to_owned()),
            updated_at_ms: t0 - 1_000,
        };

        let records = vec![
            EligibleReminderRecord {
                promise: p_done,
                reminder: None,
            },
            EligibleReminderRecord {
                promise: p_cancel,
                reminder: None,
            },
            EligibleReminderRecord {
                promise: p_no_due,
                reminder: None,
            },
            EligibleReminderRecord {
                promise: p_snoozed,
                reminder: None,
            },
            EligibleReminderRecord {
                promise: p_already,
                reminder: Some(already_rem),
            },
        ];

        let plan =
            evaluate_scheduler_plan(&records, t0, "UTC", None, &ReminderEngineConfig::default());
        assert!(plan.dispatch_now.is_empty());
        assert_eq!(plan.next_wakeup_ms, Some(t0 + 3_600_000));
    }
}
