use serde::Serialize;

use crate::domain::{Promise, PromiseStatus};

pub const DEFAULT_DATE_ONLY_REMINDER_HOUR: i8 = 9;
pub const DEFAULT_SNOOZE_DURATION_MS: i64 = 3_600_000;

/// Persistent reminder delivery & retry tracking record stored in encrypted SQLite (`promise_reminders`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PromiseReminderState {
    pub promise_id: String,
    pub reminder_presented: bool,
    pub presented_due_ms: Option<i64>,
    pub last_notified_at_ms: Option<i64>,
    pub delivery_attempts: u32,
    pub next_retry_at_ms: Option<i64>,
    pub last_delivery_error: Option<String>,
    pub active_delivery_token: Option<String>,
    pub os_notification_id: Option<String>,
    pub updated_at_ms: i64,
}

/// Pair of an open scheduled/snoozed promise and its persistent reminder delivery state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EligibleReminderRecord {
    pub promise: Promise,
    pub reminder: Option<PromiseReminderState>,
}

/// Supported user actions invoked directly from an OS native reminder notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NotificationActionKind {
    Done,
    SnoozeOneHour,
}

impl NotificationActionKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Done => "done",
            Self::SnoozeOneHour => "snooze_1h",
        }
    }

    pub fn parse(raw: &str) -> Option<Self> {
        match raw.trim() {
            "done" => Some(Self::Done),
            "snooze_1h" => Some(Self::SnoozeOneHour),
            _ => None,
        }
    }
}

/// Result of handling a native notification action (`Done` or `Snooze 1 hour`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NotificationActionOutcome {
    Completed(Promise),
    AlreadyDone(Promise),
    Snoozed(Promise),
    NotOpen { id: String, status: PromiseStatus },
    NotFound(String),
    DuplicateActionIgnored,
    InvalidMetadata(String),
}

/// Non-sensitive native notification capability and health snapshot exposed to UI settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationCapabilityStatus {
    pub backend: String,
    pub available: bool,
    pub actions_supported: bool,
    pub message: String,
    pub last_error: Option<String>,
}
